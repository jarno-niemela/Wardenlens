//! A fake live hub for the browser tests of live video (task #305, ADR 0011 section 8): the committed synthetic
//! H.264 fixture (`fixtures/testpattern-320x180.mp4`, ffmpeg's `testsrc2`, no site footage) served as a core
//! [`LiveSource`], so the real `wardenlens-api` live routes (HTTP and WebSocket) carry it to a real Chrome.
//!
//! The hub answers every subscription with the fixture's init segment and its fragments, then holds the stream
//! open (a live source does not end), so a test can show that Chrome closes a request: [`HubSnapshot::open`] counts the
//! subscriptions alive, and [`LiveHub::wait_until`] waits for a condition on the snapshot by a `watch` channel, never
//! by sleeping. Every subscribe is recorded with the camera, stream and mode that were asked for.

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
/// MP4 (`frag_keyframe`), 27 002 bytes. The generation command is in ADR 0011 section 8 and `fixtures/README`.
pub const FIXTURE_MP4: &[u8] = include_bytes!("../fixtures/testpattern-320x180.mp4");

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
}

struct Shared {
    fixture: Fixture,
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
        Ok(Self {
            shared: Arc::new(Shared {
                fixture: Fixture::parse(FIXTURE_MP4)?,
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

/// One subscription: the fixture's fragments, then silence.
pub struct HubSub {
    request: LiveRequest,
    init: LiveInit,
    pending: std::collections::VecDeque<LiveFragment>,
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

    fn next(&mut self) -> impl Future<Output = LiveItem> + Send {
        let next = self.pending.pop_front();
        async move {
            match next {
                Some(fragment) => LiveItem::Fragment(fragment),
                // A live source does not end: the stream stays open until the client (or the route) closes it.
                None => std::future::pending().await,
            }
        }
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
