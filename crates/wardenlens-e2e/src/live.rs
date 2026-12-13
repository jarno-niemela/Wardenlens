//! A fake live hub for the browser tests of live video (task #305, ADR 0011 section 8): the committed synthetic
//! H.264 fixture (`fixtures/testpattern-320x180.mp4`, ffmpeg's `testsrc2`, no site footage) served as a core
//! [`LiveSource`], so the real `wardenlens-api` live routes (HTTP and WebSocket) carry it to a real Chrome.
//!
//! The hub answers every subscription with the fixture's init segment and its fragments, then holds the stream
//! open (a live source does not end), so a test can show that Chrome closes a request: [`HubSnapshot::open`] counts the
//! subscriptions alive, and [`LiveHub::wait_until`] waits for a condition on the snapshot by a `watch` channel, never
//! by sleeping. Every subscribe is recorded with the camera, stream and mode that were asked for.
//!
//! [`LiveHub::endless`] is the same hub for a test that needs a picture that **keeps moving** (a screenshot of playing tiles,
//! #637): after the fixture's fragments it goes on delivering them again, one every `ENDLESS_PACE` (a live camera's pace,
//! a little faster than real time so the playhead is never starved), each moved forward on the media timeline by whole
//! periods of the fixture. That pacing is the fake camera's own rate; no test waits on it.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use tokio::sync::watch;
use wardenlens_api::{LiveSettings, ShutdownSignal};
use wardenlens_core::camera::CameraId;
use wardenlens_core::live::{
    ClassifierConfig, ClientClass, ClientClassifier, LiveError, LiveFragment, LiveInit, LiveItem,
    LiveLimits, LiveLimitsInput, LiveSource, LiveSubscription, Mode, Stream,
};

use crate::error::Error;

/// The committed fixture: 2 s, 20 frames, 10 fps, 320x180, Constrained Baseline level 3.0, two keyframes, fragmented
/// MP4 (`frag_keyframe`), 27 002 bytes. The generation command is in ADR 0011 section 8.
pub const FIXTURE_MP4: &[u8] = include_bytes!("../fixtures/testpattern-320x180.mp4");

/// How often an [`LiveHub::endless`] hub delivers one more fragment. Each fixture fragment holds one second of picture, so a
/// shorter pace keeps the buffer growing slowly and the picture never runs dry.
pub(crate) const ENDLESS_PACE: Duration = Duration::from_millis(900);

/// What one subscribe asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveRequest {
    /// The camera id.
    pub camera: String,
    /// `main` or `sub`.
    pub stream: Stream,
    /// `all` or `keyframes`.
    pub mode: Mode,
}

/// What the hub has seen so far.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HubSnapshot {
    /// Every subscribe, in order.
    pub requests: Vec<LiveRequest>,
    /// Subscriptions alive now: opened and not yet dropped by the route (the browser closed the stream, or the
    /// route ended it).
    pub open: usize,
    /// What each of those subscriptions asked for.
    pub live: Vec<LiveRequest>,
}

impl HubSnapshot {
    /// How many subscriptions of `stream` of `camera` are alive now.
    #[must_use]
    pub fn open_of(&self, camera: &str, stream: Stream) -> usize {
        self.live
            .iter()
            .filter(|r| r.camera == camera && r.stream == stream)
            .count()
    }

    /// How many subscribes asked for `stream` of `camera` so far.
    #[must_use]
    pub fn asked(&self, camera: &str, stream: Stream) -> usize {
        self.requests
            .iter()
            .filter(|r| r.camera == camera && r.stream == stream)
            .count()
    }
}

/// The fixture cut into what a hub serves.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fixture {
    /// `ftyp` and `moov`.
    pub init: Bytes,
    /// `video/mp4; codecs="avc1.PPCCLL"`, read from the fixture's `avcC`.
    pub mime: String,
    /// Each `moof` with its `mdat`.
    pub fragments: Vec<Bytes>,
}

fn be32(data: &[u8], at: usize) -> Option<usize> {
    let bytes: [u8; 4] = data.get(at..at.checked_add(4)?)?.try_into().ok()?;
    usize::try_from(u32::from_be_bytes(bytes)).ok()
}

/// The `(type, whole box)` pieces of `data`. A box that does not fit ends the list.
fn boxes(data: &[u8]) -> Vec<([u8; 4], &[u8])> {
    let mut out = Vec::new();
    let mut at = 0_usize;
    while let (Some(size), Some(kind)) = (
        be32(data, at),
        data.get(at.saturating_add(4)..at.saturating_add(8)),
    ) {
        let Some(whole) = at.checked_add(size).and_then(|end| data.get(at..end)) else {
            break;
        };
        let Ok(kind) = <[u8; 4]>::try_from(kind) else {
            break;
        };
        if size < 8 {
            break;
        }
        out.push((kind, whole));
        at = at.saturating_add(size);
    }
    out
}

impl Fixture {
    /// Cuts `file` (a fragmented MP4: `ftyp`, `moov`, then `moof` and `mdat` pairs, anything else ignored).
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the file has no `ftyp`, `moov` or fragment, or no `avcC` to name the codec from.
    pub fn parse(file: &[u8]) -> Result<Self, Error> {
        let bad = |what: &str| Error::World(format!("the video fixture: {what}"));
        let mut init = Vec::new();
        let mut fragments = Vec::new();
        let mut head: Option<&[u8]> = None;
        let mut movie: Option<&[u8]> = None;
        for (kind, whole) in boxes(file) {
            match &kind {
                b"ftyp" | b"moov" => {
                    init.extend_from_slice(whole);
                    if &kind == b"moov" {
                        movie = Some(whole);
                    }
                }
                b"moof" => head = Some(whole),
                b"mdat" => {
                    if let Some(moof) = head.take() {
                        fragments.push(Bytes::from([moof, whole].concat()));
                    }
                }
                _ => {}
            }
        }
        let movie = movie.ok_or_else(|| bad("no moov"))?;
        if fragments.is_empty() || init.len() == movie.len() {
            return Err(bad("no ftyp or no fragment"));
        }
        let at = movie
            .windows(4)
            .position(|w| w == b"avcC")
            .ok_or_else(|| bad("no avcC"))?;
        // avcC: configurationVersion, AVCProfileIndication, profile_compatibility, AVCLevelIndication.
        let codec = movie
            .get(at.saturating_add(5)..at.saturating_add(8))
            .ok_or_else(|| bad("a truncated avcC"))?;
        let mime = format!("video/mp4; codecs=\"avc1.{}\"", crate::bundle::hex(codec));
        Ok(Self {
            init: Bytes::from(init),
            mime,
            fragments,
        })
    }

    /// The `n`th fragment of the endless sequence: fragment `n % len` of the file with the decode time (`tfdt`) of **every**
    /// track (`traf`) moved forward by `n / len` whole periods of the file, so that the pictures follow each other on the media
    /// timeline instead of being played over the first ones.
    ///
    /// A track's period is the file's real span on it: from the `tfdt` of the first fragment to the end of the last one (its
    /// `tfdt` plus the sum of its sample durations, from the `trun`s, the `tfhd` default or the init segment's `trex`
    /// default), so fragments of unequal length leave no hole. A last fragment that carries no duration at all is taken to be
    /// as long as the gap before it. Tracks are paired across fragments by `track_ID`, whatever the order of the `traf`s. `None` when the file has fewer than two fragments (no period), when the fragments do not
    /// all have the same set of distinct track IDs, when a track has no `tfdt` or a zero period, or when a time would overflow (a
    /// 32-bit `tfdt` must stay 32-bit); the caller then has nothing more to deliver, and no track is ever moved alone.
    #[must_use]
    pub fn nth_fragment(&self, n: u64) -> Option<Bytes> {
        let len = u64::try_from(self.fragments.len()).ok()?;
        let trex = trex_durations(&self.init);
        let tracks = |fragment: &Bytes| tracks_of(fragment, &trex);
        let first = tracks(self.fragments.first()?)?;
        let last = tracks(self.fragments.last()?)?;
        let before_last = tracks(self.fragments.get(self.fragments.len().checked_sub(2)?)?)?;
        let source = self
            .fragments
            .get(usize::try_from(n.checked_rem(len)?).ok()?)?;
        let own = tracks(source)?;
        // The same set of distinct track IDs in every fragment that is looked at; the order of the `traf`s is free.
        let ids = |t: &[Track]| {
            let mut ids: Vec<u32> = t.iter().map(|t| t.id).collect();
            ids.sort_unstable();
            ids
        };
        let want = ids(&first);
        if want.windows(2).any(|w| w.first() == w.get(1))
            || [&last, &before_last, &own].iter().any(|t| ids(t) != want)
        {
            return None;
        }
        let loops = n.checked_div(len)?;
        let mut bytes = source.to_vec();
        for track in &own {
            let (first, last, before) = (
                by_id(&first, track.id)?,
                by_id(&last, track.id)?,
                by_id(&before_last, track.id)?,
            );
            let tail = if last.duration > 0 {
                last.duration
            } else {
                last.time.checked_sub(before.time)?
            };
            let period = last.time.checked_add(tail)?.checked_sub(first.time)?;
            if period == 0 {
                return None;
            }
            let moved = track.time.checked_add(period.checked_mul(loops)?)?;
            if track.wide {
                bytes
                    .get_mut(track.at..track.at.checked_add(8)?)?
                    .copy_from_slice(&moved.to_be_bytes());
            } else {
                let narrow = u32::try_from(moved).ok()?;
                bytes
                    .get_mut(track.at..track.at.checked_add(4)?)?
                    .copy_from_slice(&narrow.to_be_bytes());
            }
        }
        Some(Bytes::from(bytes))
    }
}

/// The box named `kind` among the boxes that fill `data[from..to]`: its payload range (after the 8-byte header).
fn child(data: &[u8], from: usize, to: usize, kind: [u8; 4]) -> Option<(usize, usize)> {
    let mut at = from;
    while at.checked_add(8)? <= to {
        let size = be32(data, at)?;
        let end = at.checked_add(size)?;
        if size < 8 || end > to {
            return None;
        }
        if data.get(at.checked_add(4)?..at.checked_add(8)?)? == kind.as_slice() {
            return Some((at.checked_add(8)?, end));
        }
        at = end;
    }
    None
}

/// Every box named `kind` among the boxes that fill `data[from..to]`: payload ranges. `None` when a box does not fit.
fn children(data: &[u8], from: usize, to: usize, kind: [u8; 4]) -> Option<Vec<(usize, usize)>> {
    let mut out = Vec::new();
    let mut at = from;
    while at.checked_add(8)? <= to {
        let size = be32(data, at)?;
        let end = at.checked_add(size)?;
        if size < 8 || end > to {
            return None;
        }
        if data.get(at.checked_add(4)?..at.checked_add(8)?)? == kind.as_slice() {
            out.push((at.checked_add(8)?, end));
        }
        at = end;
    }
    Some(out)
}

/// A 32-bit big-endian field at `at` of `data`, which must lie below `to`.
fn field(data: &[u8], at: usize, to: usize) -> Option<u32> {
    (at.checked_add(4)? <= to).then_some(())?;
    u32::try_from(be32(data, at)?).ok()
}

/// The `default_sample_duration` of every `trex` of an init segment: `(track_ID, duration)`.
fn trex_durations(init: &[u8]) -> Vec<(u32, u32)> {
    let read = || -> Option<Vec<(u32, u32)>> {
        let (moov_from, moov_to) = child(init, 0, init.len(), *b"moov")?;
        let (mvex_from, mvex_to) = child(init, moov_from, moov_to, *b"mvex")?;
        children(init, mvex_from, mvex_to, *b"trex")?
            .into_iter()
            .map(|(from, to)| {
                // version and flags, track_ID, default_sample_description_index, default_sample_duration.
                Some((
                    field(init, from.checked_add(4)?, to)?,
                    field(init, from.checked_add(12)?, to)?,
                ))
            })
            .collect()
    };
    read().unwrap_or_default()
}

/// One track (`traf`) of a fragment.
struct Track {
    /// Its `track_ID` (from the `tfhd`): tracks of different fragments are paired by it, never by position.
    id: u32,
    /// Its `baseMediaDecodeTime`.
    time: u64,
    /// Where the bytes of the time start.
    at: usize,
    /// Whether the time is the 64-bit form (`tfdt` version 1) rather than the 32-bit one (version 0).
    wide: bool,
    /// The sum of its sample durations in the fragment, `0` when the fragment does not say.
    duration: u64,
}

/// The sum of the sample durations of one `traf`: every `trun`'s per-sample durations, or the sample count times the
/// `tfhd`'s default (the init segment's `trex` default when the `tfhd` has none). `0` when none of them is given.
fn sample_durations(fragment: &[u8], traf: (usize, usize), trex: &[(u32, u32)]) -> Option<u64> {
    let (from, to) = traf;
    let (head_from, head_to) = child(fragment, from, to, *b"tfhd")?;
    let flags = field(fragment, head_from, head_to)?;
    let track_id = field(fragment, head_from.checked_add(4)?, head_to)?;
    let mut at = head_from.checked_add(8)?;
    if flags & 0x01 != 0 {
        at = at.checked_add(8)?;
    }
    if flags & 0x02 != 0 {
        at = at.checked_add(4)?;
    }
    let default = if flags & 0x08 != 0 {
        field(fragment, at, head_to)?
    } else {
        trex.iter()
            .find(|(id, _)| *id == track_id)
            .map_or(0, |(_, d)| *d)
    };
    let mut total = 0_u64;
    for (run_from, run_to) in children(fragment, from, to, *b"trun")? {
        let flags = field(fragment, run_from, run_to)?;
        let count = u64::from(field(fragment, run_from.checked_add(4)?, run_to)?);
        let mut at = run_from.checked_add(8)?;
        if flags & 0x01 != 0 {
            at = at.checked_add(4)?;
        }
        if flags & 0x04 != 0 {
            at = at.checked_add(4)?;
        }
        let present = [0x100_u32, 0x200, 0x400, 0x800]
            .iter()
            .filter(|bit| flags & **bit != 0)
            .count();
        let stride = present.checked_mul(4)?;
        // The samples must fit in the box: this bounds `count` by the bytes that are there.
        let needed = usize::try_from(count).ok()?.checked_mul(stride)?;
        if at.checked_add(needed)? > run_to {
            return None;
        }
        if flags & 0x100 != 0 {
            for i in 0..usize::try_from(count).ok()? {
                let sample = at.checked_add(i.checked_mul(stride)?)?;
                total = total.checked_add(u64::from(field(fragment, sample, run_to)?))?;
            }
        } else {
            total = total.checked_add(count.checked_mul(u64::from(default))?)?;
        }
    }
    Some(total)
}

/// The track of `tracks` with `track_ID` `id`.
fn by_id(tracks: &[Track], id: u32) -> Option<&Track> {
    tracks.iter().find(|t| t.id == id)
}

/// The tracks of a fragment (`moof/traf`), in order. `None` when the fragment has no track, a track has no `tfdt`, or a box
/// does not fit.
fn tracks_of(fragment: &[u8], trex: &[(u32, u32)]) -> Option<Vec<Track>> {
    let (moof_from, moof_to) = child(fragment, 0, fragment.len(), *b"moof")?;
    let trafs = children(fragment, moof_from, moof_to, *b"traf")?;
    if trafs.is_empty() {
        return None;
    }
    trafs
        .into_iter()
        .map(|traf| {
            let (head_from, head_to) = child(fragment, traf.0, traf.1, *b"tfhd")?;
            let id = field(fragment, head_from.checked_add(4)?, head_to)?;
            let (tfdt_from, tfdt_to) = child(fragment, traf.0, traf.1, *b"tfdt")?;
            let version = *fragment.get(tfdt_from)?;
            let at = tfdt_from.checked_add(4)?;
            let (time, wide) = if version == 1 {
                let raw: [u8; 8] = fragment.get(at..at.checked_add(8)?)?.try_into().ok()?;
                (
                    (at.checked_add(8)? <= tfdt_to).then_some(u64::from_be_bytes(raw))?,
                    true,
                )
            } else {
                (u64::from(field(fragment, at, tfdt_to)?), false)
            };
            // Durations that cannot be read count as not given (the caller then takes the gap before the last fragment).
            let duration = sample_durations(fragment, traf, trex).unwrap_or(0);
            Some(Track {
                id,
                time,
                at,
                wide,
                duration,
            })
        })
        .collect()
}

struct Shared {
    fixture: Fixture,
    /// Whether a subscription goes on delivering after the fixture's own fragments ([`LiveHub::endless`]).
    endless: bool,
    state: watch::Sender<HubSnapshot>,
}

/// The fake hub. Cheap to clone; every clone is the same hub.
#[derive(Clone)]
pub struct LiveHub {
    shared: Arc<Shared>,
}

impl std::fmt::Debug for LiveHub {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveHub").finish_non_exhaustive()
    }
}

impl LiveHub {
    /// A hub serving [`FIXTURE_MP4`].
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the committed fixture cannot be cut (it is pinned by a test, so never).
    pub fn new() -> Result<Self, Error> {
        Self::build(false)
    }

    /// A hub that, after the fixture's fragments, goes on delivering them again (moved forward on the media timeline), one
    /// every `ENDLESS_PACE`, so that a picture keeps moving for as long as a test needs it (#637).
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the committed fixture cannot be cut (it is pinned by a test, so never).
    pub fn endless() -> Result<Self, Error> {
        Self::build(true)
    }

    fn build(endless: bool) -> Result<Self, Error> {
        Ok(Self {
            shared: Arc::new(Shared {
                fixture: Fixture::parse(FIXTURE_MP4)?,
                endless,
                state: watch::channel(HubSnapshot::default()).0,
            }),
        })
    }

    /// The router's live settings over this hub, for a client of `class`: `Local` uses the default lists (loopback is
    /// local, so Chrome may use HTTP); `Remote` empties `live.local_networks`, so even the loopback browser is a remote
    /// client, is refused HTTP live (`403 transport_not_allowed`) and uses the WebSocket (ADR 0008 section 8).
    ///
    /// # Errors
    ///
    /// [`Error::World`] when the default live limits are refused (they never are).
    pub fn settings(&self, class: ClientClass) -> Result<LiveSettings, Error> {
        let limits = LiveLimits::new(LiveLimitsInput::default())
            .map_err(|e| Error::World(format!("the live limits: {e}")))?;
        let settings = LiveSettings::new(self.clone(), limits, ShutdownSignal::never());
        Ok(match class {
            ClientClass::Remote => {
                settings.with_classifier(ClientClassifier::new(ClassifierConfig {
                    local_networks: Vec::new(),
                    ..ClassifierConfig::default()
                }))
            }
            _ => settings,
        })
    }

    /// What the hub has seen now.
    #[must_use]
    pub fn snapshot(&self) -> HubSnapshot {
        self.shared.state.borrow().clone()
    }

    /// Waits until `condition` holds of the snapshot and returns it. The wait is on a channel the hub signals on every
    /// change, never a sleep; `guard` only bounds a test that would hang.
    ///
    /// # Errors
    ///
    /// [`Error::WaitTimeout`] naming `what` when the condition does not hold within `guard`.
    pub async fn wait_until(
        &self,
        what: &str,
        guard: Duration,
        mut condition: impl FnMut(&HubSnapshot) -> bool,
    ) -> Result<HubSnapshot, Error> {
        let mut rx = self.shared.state.subscribe();
        let waited = tokio::time::timeout(guard, rx.wait_for(|s| condition(s))).await;
        match waited {
            Ok(Ok(snapshot)) => Ok(snapshot.clone()),
            _ => Err(Error::WaitTimeout {
                what: what.to_owned(),
                secs: guard.as_secs(),
                detail: format!("; the hub saw {:?}", self.snapshot()),
            }),
        }
    }
}

/// One subscription: the fixture's fragments, then silence (or, on an [`LiveHub::endless`] hub, more fragments).
pub struct HubSub {
    request: LiveRequest,
    init: LiveInit,
    pending: std::collections::VecDeque<LiveFragment>,
    /// The index of the next fragment of the endless sequence.
    next_endless: u64,
    /// When the next endless fragment is due. Kept here, not in the wait, so a `next` that is dropped (the route races it
    /// with other events) does not restart the pace.
    next_due: tokio::time::Instant,
    shared: Arc<Shared>,
}

impl Drop for HubSub {
    fn drop(&mut self) {
        self.shared.state.send_modify(|s| {
            s.open = s.open.saturating_sub(1);
            if let Some(at) = s.live.iter().position(|r| *r == self.request) {
                s.live.remove(at);
            }
        });
    }
}

impl LiveSubscription for HubSub {
    fn init(&self) -> &LiveInit {
        &self.init
    }

    async fn next(&mut self) -> LiveItem {
        if let Some(fragment) = self.pending.pop_front() {
            return LiveItem::Fragment(fragment);
        }
        if self.shared.endless {
            // The wait comes first and the index and the due time move only after it: a wait that is dropped (the route
            // races this future with other events) loses no fragment and does not restart the pace.
            tokio::time::sleep_until(self.next_due).await;
            if let Some(bytes) = self.shared.fixture.nth_fragment(self.next_endless) {
                self.next_endless = self.next_endless.saturating_add(1);
                // One pace after the later of the due time and now: a reader that was slow does not get a burst of fragments
                // to catch up on (the pace is a minimum gap between fragments, not a schedule).
                let from = self.next_due.max(tokio::time::Instant::now());
                self.next_due = from.checked_add(ENDLESS_PACE).unwrap_or(from);
                let seq = self.next_endless;
                return LiveItem::Fragment(LiveFragment::new(
                    seq,
                    seq.saturating_mul(1000),
                    1000,
                    true,
                    bytes,
                ));
            }
        }
        // A live source does not end: the stream stays open until the client (or the route) closes it.
        std::future::pending().await
    }
}

impl LiveSource for LiveHub {
    type Subscription = HubSub;

    fn subscribe(
        &self,
        camera: &CameraId,
        stream: Stream,
        mode: Mode,
    ) -> impl Future<Output = Result<HubSub, LiveError>> + Send {
        let fixture = &self.shared.fixture;
        let init = LiveInit::new(fixture.mime.clone(), fixture.init.clone(), 320, 180);
        let own = u64::try_from(fixture.fragments.len()).unwrap_or(u64::MAX);
        let pending = fixture
            .fragments
            .iter()
            .enumerate()
            .map(|(i, bytes)| {
                let seq = u64::try_from(i).unwrap_or(u64::MAX).saturating_add(1);
                LiveFragment::new(seq, seq.saturating_mul(1000), 1000, true, bytes.clone())
            })
            .collect();
        let request = LiveRequest {
            camera: camera.as_str().to_owned(),
            stream,
            mode,
        };
        let sub = HubSub {
            request: request.clone(),
            init,
            pending,
            next_endless: own,
            next_due: tokio::time::Instant::now()
                .checked_add(ENDLESS_PACE)
                .unwrap_or_else(tokio::time::Instant::now),
            shared: Arc::clone(&self.shared),
        };
        self.shared.state.send_modify(|s| {
            s.live.push(request.clone());
            s.requests.push(request);
            s.open = s.open.saturating_add(1);
        });
        std::future::ready(Ok(sub))
    }
}

#[cfg(test)]
#[path = "live_tests.rs"]
mod tests;
