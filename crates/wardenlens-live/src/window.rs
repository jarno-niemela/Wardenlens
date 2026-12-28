//! The shared retained window and its cursors (ADR 0008 section 1). The window is the only store of
//! fragment data: two deques under one mutex (the all-frames fragments and the keyframe views), read through
//! per-subscriber cursors. Nothing is queued per subscriber, so memory is bounded by the window cap whatever
//! the subscriber count. The frames are fragmented here, by the two [`LiveWriter`]s of the stream (ADR 0008
//! section 2 and 3); the window rules (eviction, lag, epochs and loss) work on the fragments.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use bytes::Bytes;
use tokio::sync::Notify;
use wardenlens_core::live::{LiveEndReason, LiveInit};
use wardenlens_core::recording::MediaClock;
use wardenlens_core::time::MonoMs;
use wardenlens_core::video::{Frame, H264Params, contains_b_slice};
use wardenlens_mp4::{
    H264Params as Mp4Params, LiveFragment, LiveFrame, LiveMode, LiveOutput, LiveWriter, Mp4Error,
};

use crate::hub::{HubFragment, HubItem};
use crate::limits::{Caps, FRAME_OVERHEAD_BYTES, LAG_FLOOR_TICKS, MAX_PARAM_SET_BYTES};

/// One retained fragment, with the bytes charged for it.
struct Entry {
    frag: Arc<HubFragment>,
    size: usize,
}

/// One deque of fragments. `ord` of an entry is `base_ord` plus its index; it grows by one per retained
/// entry for the life of the hub, so a cursor that fell behind `base_ord` is detectable (lag rule (a)).
struct Ring {
    entries: VecDeque<Entry>,
    base_ord: u64,
    bytes: usize,
}

impl Ring {
    fn new() -> Self {
        Self {
            entries: VecDeque::new(),
            base_ord: 0,
            bytes: 0,
        }
    }

    fn next_ord(&self) -> u64 {
        self.base_ord
            .saturating_add(u64::try_from(self.entries.len()).unwrap_or(u64::MAX))
    }

    fn entry(&self, ord: u64) -> Option<&Entry> {
        let idx = usize::try_from(ord.checked_sub(self.base_ord)?).ok()?;
        self.entries.get(idx)
    }

    fn push(&mut self, e: Entry) {
        self.bytes = self.bytes.saturating_add(e.size);
        self.entries.push_back(e);
    }

    fn pop_front(&mut self) -> bool {
        let Some(e) = self.entries.pop_front() else {
            return false;
        };
        self.bytes = self.bytes.saturating_sub(e.size);
        self.base_ord = self.base_ord.saturating_add(1);
        true
    }

    fn clear(&mut self) {
        self.base_ord = self.next_ord();
        self.entries.clear();
        self.bytes = 0;
    }

    fn head_tfdt(&self) -> u64 {
        self.entries.back().map_or(0, |e| e.frag.tfdt())
    }
}

/// One subscriber's cursor: everything it owns is a handful of integers, never a fragment.
pub(crate) struct Cursor {
    /// The keyframe view (own deque and sequence space) instead of every access unit.
    keyframes: bool,
    /// No viewer: it does not count for `live.max_streams`.
    in_process: bool,
    next_ord: u64,
    joined_at: MonoMs,
    /// The window head (`next_ord`) at join: the join burst is over once the cursor has reached it.
    burst_end: u64,
    burst_done: bool,
    /// Since when the trail has exceeded the lag threshold without a break.
    over_since: Option<MonoMs>,
    pub(crate) ended: Option<LiveEndReason>,
    pub(crate) notify: Arc<Notify>,
}

/// The two writers of a stream: every access unit, and keyframes only (#298, ADR 0008 section 3).
struct Writers {
    all: LiveWriter,
    key: LiveWriter,
}

pub(crate) struct State {
    /// `Some(reason)` once closed: readers drain the window, then end with `reason`.
    pub(crate) closed: Option<LiveEndReason>,
    /// A refusal that lasts until the process restarts (ADR 0008 section 1: a B slice was seen).
    sticky: Option<Sticky>,
    pub(crate) seq: u64,
    /// The parameter sets in force, kept across every epoch end except a parameter change.
    params: Option<Arc<H264Params>>,
    /// The same, validated for the muxer. `Some` exactly when `params` is.
    mp4_params: Option<Mp4Params>,
    writers: Option<Writers>,
    /// The init segment of the running epoch; `None` between an epoch end and the next keyframe.
    init: Option<Arc<LiveInit>>,
    /// Counts epoch ends (and starts at 0).
    epoch: u64,
    clock: MediaClock,
    /// The epoch's first keyframe was seen: the clock runs.
    clock_started: bool,
    /// Dropping frames until a keyframe: before the first one, after a loss, after an overrun or epoch end.
    waiting_key: bool,
    frames: Ring,
    /// The `ord` of every keyframe fragment in `frames`, oldest first; the window always starts at one.
    keys: VecDeque<u64>,
    /// The keyframe views, built while a keyframes subscriber exists.
    views: Ring,
    /// What the all-frames writer holds back (its buffer is charged once, against `W`).
    held_charge: usize,
    gop_start_tfdt: u64,
    prev_gop_ticks: u64,
    last_at: Option<MonoMs>,
    /// The latest stamp handed out; `last_at` mirrors it once a frame was accepted.
    last_stamp: MonoMs,
    /// A stall already ended the epoch and no frame arrived since.
    stalled: bool,
    subs: BTreeMap<u64, Cursor>,
    next_id: u64,
    /// Wakes `LiveSource::subscribe` callers waiting for the first init segment (or a close).
    pub(crate) init_notify: Arc<Notify>,
}

/// Who joins, and what for.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Joiner {
    pub(crate) keyframes: bool,
    pub(crate) in_process: bool,
}

/// Why the hub refuses everything, for good.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sticky {
    /// A B slice: PTS = DTS is a precondition of the live path.
    BFrames,
}

/// Why a join was refused.
pub(crate) enum JoinError {
    Full(usize),
    Closed,
    BFrames,
    NotStarted,
}

/// A successful join.
pub(crate) struct Joined {
    pub(crate) id: u64,
    pub(crate) notify: Arc<Notify>,
    pub(crate) init: Arc<LiveInit>,
}

/// What a writer error means for the stream (ADR 0008 section 1, loss and epoch).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Reaction {
    /// The frame is lost: drop frames until the next keyframe, keep the epoch.
    Loss,
    /// The writer cannot continue this epoch: end it (the writers are reset).
    EpochEnd,
}

/// How the hub reacts to a writer's refusal. A frame the writer finds bad, and a time step it cannot span,
/// are a loss; every other error ends the epoch (recovery is `end_epoch`, as #298 documents).
pub(crate) fn react(e: &Mp4Error) -> Reaction {
    match e {
        Mp4Error::EmptySample
        | Mp4Error::SampleTooLarge { .. }
        | Mp4Error::InvalidAvcc
        | Mp4Error::StepTooLarge { .. } => Reaction::Loss,
        _ => Reaction::EpochEnd,
    }
}

fn params_charge(p: &H264Params) -> usize {
    p.sps
        .capacity()
        .saturating_add(p.pps.capacity())
        .saturating_add(FRAME_OVERHEAD_BYTES)
}

fn charge_params(p: Option<&Arc<H264Params>>) -> usize {
    p.map_or(0, |p| params_charge(p))
}

/// The bytes a frame is charged against the window before it is fragmented: its buffer **capacity** (what is
/// really held) plus the fixed per-frame overhead.
pub(crate) fn charge(frame: &Frame) -> usize {
    frame.data.capacity().saturating_add(FRAME_OVERHEAD_BYTES)
}

fn buffer_charge(capacity: usize) -> usize {
    if capacity == 0 {
        0
    } else {
        capacity.saturating_add(FRAME_OVERHEAD_BYTES)
    }
}

fn live_init(p: &Mp4Params, init: &[u8]) -> LiveInit {
    let i = p.info();
    LiveInit::new(
        format!(
            "video/mp4; codecs=\"avc1.{:02x}{:02x}{:02x}\"",
            i.profile_idc, i.constraint_flags, i.level_idc
        ),
        Bytes::copy_from_slice(init),
        p.width(),
        p.height(),
    )
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            closed: None,
            sticky: None,
            seq: 0,
            params: None,
            mp4_params: None,
            writers: None,
            init: None,
            epoch: 0,
            clock: MediaClock::default(),
            clock_started: false,
            waiting_key: true,
            frames: Ring::new(),
            keys: VecDeque::new(),
            views: Ring::new(),
            held_charge: 0,
            gop_start_tfdt: 0,
            prev_gop_ticks: 0,
            last_at: None,
            last_stamp: MonoMs::from_millis(0),
            stalled: false,
            subs: BTreeMap::new(),
            next_id: 0,
            init_notify: Arc::new(Notify::new()),
        }
    }

    /// Bytes charged against `W`: every fragment of both deques, the frame the writer holds back and the
    /// parameter sets.
    pub(crate) fn used_bytes(&self) -> usize {
        self.frames
            .bytes
            .saturating_add(self.views.bytes)
            .saturating_add(self.held_charge)
            .saturating_add(charge_params(self.params.as_ref()))
    }

    /// The stamp for a frame read at `read`: never earlier than the previous stamp.
    pub(crate) fn clamp_stamp(&self, read: MonoMs) -> MonoMs {
        self.last_stamp.max(read)
    }

    pub(crate) fn retained_entries(&self) -> usize {
        self.frames.entries.len()
    }

    pub(crate) fn retained_views(&self) -> usize {
        self.views.entries.len()
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn subscriber_count(&self) -> usize {
        self.subs.len()
    }

    // ---- ending ----

    /// Ends the live cursors with `reason`; `only_all` leaves the keyframe-view cursors connected.
    fn end_cursors(&mut self, reason: LiveEndReason, only_all: bool) {
        for c in self.subs.values_mut() {
            if only_all && c.keyframes {
                continue;
            }
            if c.ended.is_none() {
                c.ended = Some(reason);
            }
            c.notify.notify_one();
        }
    }

    fn clear_frames(&mut self) {
        self.frames.clear();
        self.keys.clear();
        self.waiting_key = true;
    }

    /// Epoch end: every subscriber ends with `reason`, both deques are cleared, the media clock and the
    /// writers are new, the next epoch starts at the next keyframe. The parameter sets are kept (the caller
    /// replaces them for a parameter change).
    fn end_epoch(&mut self, reason: LiveEndReason) {
        // The writers restart on their own (an `Init`) only for a gap; here the hub ends the epoch, so their
        // held frames belong to an epoch nobody is reading any more: the flushed fragments are discarded.
        if let Some(w) = self.writers.as_mut() {
            let _ = w.all.end_epoch();
            let _ = w.key.end_epoch();
        }
        self.end_window(reason);
        self.clock = MediaClock::default();
        self.clock_started = false;
    }

    /// The window side of an epoch end (also used when a writer restarted itself).
    fn end_window(&mut self, reason: LiveEndReason) {
        self.end_cursors(reason, false);
        self.clear_frames();
        self.views.clear();
        self.held_charge = 0;
        self.init = None;
        self.epoch = self.epoch.saturating_add(1);
    }

    /// A GOP overrun: only the all-frames cursors end (`restarted`); the epoch, its clock and the keyframe
    /// view continue.
    fn overrun(&mut self) {
        self.end_cursors(LiveEndReason::Restarted, true);
        self.clear_frames();
    }

    pub(crate) fn close(&mut self, reason: LiveEndReason) {
        if self.closed.is_none() {
            self.closed = Some(reason);
        }
        for c in self.subs.values() {
            c.notify.notify_one();
        }
        self.init_notify.notify_waiters();
    }

    /// Rejected parameter sets (oversize, charged above `W`, or refused by the muxer): the epoch ends and the
    /// old parameters no longer describe the stream.
    fn reject_params(&mut self) {
        self.end_epoch(LiveEndReason::Restarted);
        self.params = None;
        self.mp4_params = None;
        self.writers = None;
    }

    // ---- publishing ----

    /// One frame arrives. See the module documentation of the crate for the rules this applies. The timer
    /// rules run on **every** publish, also for a frame that is dropped (a loss, an overrun, rejected params).
    pub(crate) fn publish(&mut self, frame: Frame, at: MonoMs, caps: &Caps) {
        if self.closed.is_some() || self.sticky.is_some() {
            return;
        }
        self.accept(frame, at, caps);
        self.evict_old_views(at, caps);
        self.evaluate(at, caps);
    }

    fn accept(&mut self, mut frame: Frame, at: MonoMs, caps: &Caps) {
        if let Some(prev) = self.last_at
            && !self.stalled
            && at.as_millis().saturating_sub(prev.as_millis()) > caps.stall_ms
        {
            self.end_epoch(LiveEndReason::SourceLost);
        }
        self.last_at = Some(at);
        self.last_stamp = at;
        self.stalled = false;
        self.seq = self.seq.saturating_add(1);

        if matches!(contains_b_slice(&frame.data), Ok(true)) {
            // Sticky: PTS = DTS is a precondition. The epoch ends; the hub refuses everything from now on.
            self.sticky = Some(Sticky::BFrames);
            self.end_epoch(LiveEndReason::Restarted);
            self.init_notify.notify_waiters();
            return;
        }

        let incoming = frame.params.take();
        if let Some(p) = &incoming
            && (p.sps.len() > MAX_PARAM_SET_BYTES
                || p.pps.len() > MAX_PARAM_SET_BYTES
                || params_charge(p) > caps.window_bytes)
        {
            // Hostile or broken (a buffer capacity counts too: `W` is a hard cap): the frame is not stored.
            self.reject_params();
            return;
        }
        if let Some(p) = incoming
            && self.params.as_deref() != Some(&p)
        {
            let Ok(m) = Mp4Params::new(&p.sps, &p.pps) else {
                self.reject_params();
                return;
            };
            if self.params.is_some() {
                // A parameter change: MSE cannot change them mid-stream.
                self.end_epoch(LiveEndReason::Restarted);
            }
            self.params = Some(Arc::new(p));
            self.mp4_params = Some(m);
        }
        // Init gate: without parameter sets no init segment exists, so no epoch can start. The frame is
        // refused before it starts the clock (ADR 0008 section 1).
        if self.mp4_params.is_none() {
            return;
        }

        let key = frame.is_keyframe;
        // The clock counts every frame of a running epoch, dropped ones too: media time keeps running
        // through a loss. It starts at the epoch's first keyframe, so that frame is time 0.
        if key {
            self.clock_started = true;
        }
        let dts = if self.clock_started {
            self.clock.push(frame.rtp_ts_90k)
        } else {
            0
        };
        if key {
            self.waiting_key = false;
        } else if self.waiting_key {
            return;
        } else if frame.discontinuity {
            // Loss: frames are missing, what follows cannot be decoded until the next keyframe.
            self.waiting_key = true;
            return;
        }
        let size = charge(&frame);
        if size.saturating_add(charge_params(self.params.as_ref())) > caps.window_bytes {
            // Oversize: it could never fit, handled as a loss (what is retained stays).
            self.waiting_key = true;
            return;
        }
        self.feed(frame.data, key, dts, at, caps);
    }

    /// Feeds an accepted frame to the two writers and stores what they emit.
    fn feed(&mut self, data: Vec<u8>, key: bool, dts: u64, at: MonoMs, caps: &Caps) {
        if self.writers.is_none() {
            let made = self.mp4_params.as_ref().and_then(|p| {
                Some(Writers {
                    all: LiveWriter::new(p, LiveMode::All).ok()?,
                    key: LiveWriter::new(p, LiveMode::Keyframes).ok()?,
                })
            });
            if made.is_none() {
                self.reject_params();
                return;
            }
            self.writers = made;
        }
        let wanted = self.wants_views();
        if !wanted {
            self.views.clear();
        }
        let ran = match (self.writers.as_mut(), self.mp4_params.as_ref()) {
            (Some(w), Some(p)) => {
                // The parameters travel with every frame the hub offers: a frame the writer rejects does not
                // consume them (#407 (b)), so the next frame carries them forward.
                // The key writer goes first: it only borrows, the all-frames writer takes the buffer.
                // Key views are built only while a keyframes subscriber exists, and the key writer then starts
                // its epoch (`mfhd` 1) at the first keyframe it is fed: it is reset while nobody wants views.
                let key_view = if wanted {
                    w.key.push(&LiveFrame {
                        data: &data,
                        is_sync: key,
                        dts,
                        params: Some(p),
                    })
                } else {
                    let _ = w.key.end_epoch();
                    Ok(Vec::new())
                };
                match key_view {
                    Ok(k) => w
                        .all
                        .push_owned(data, key, dts, Some(p))
                        .map(|a| (a, k, w.all.held_capacity())),
                    Err(e) => Err(e),
                }
            }
            _ => return,
        };
        match ran {
            Ok((all, views, held)) => self.store(all, views, buffer_charge(held), at, caps),
            Err(e) => self.on_writer_error(&e),
        }
    }

    /// A writer refused a frame: the frame is lost, or the epoch ends (see [`react`]).
    pub(crate) fn on_writer_error(&mut self, e: &Mp4Error) {
        match react(e) {
            Reaction::Loss => self.waiting_key = true,
            Reaction::EpochEnd => self.end_epoch(LiveEndReason::Restarted),
        }
    }

    fn store(
        &mut self,
        all: Vec<LiveOutput>,
        views: Vec<LiveOutput>,
        held: usize,
        at: MonoMs,
        caps: &Caps,
    ) {
        let mut frags: Vec<LiveFragment> = Vec::new();
        for o in all {
            match o {
                LiveOutput::Init(i) => {
                    if self.init.is_some() {
                        // The writers restarted themselves (a keyframe beyond the gap bound): the old
                        // epoch ends for every reader and what it flushed is not delivered.
                        // The keyframe that did it is the new epoch's first: the clock runs on, and the
                        // frames after it are not waiting for a keyframe.
                        self.end_window(LiveEndReason::Restarted);
                        self.waiting_key = false;
                        frags.clear();
                    }
                    if let Some(p) = &self.mp4_params {
                        self.init = Some(Arc::new(live_init(p, i.bytes())));
                    }
                    self.init_notify.notify_waiters();
                }
                LiveOutput::Fragment(f) => frags.push(f),
            }
        }
        // The window starts at a keyframe: the frame held across an overrun or a loss comes out as a delta.
        frags.retain(|f| f.is_sync || !self.keys.is_empty());
        let frag_bytes = frags.iter().fold(0usize, |a, f| {
            a.saturating_add(buffer_charge(f.bytes.capacity()))
        });
        let incoming = frag_bytes.saturating_add(held);
        let incoming_key = frags.iter().any(|f| f.is_sync);
        // The previous held frame left the writer as the fragment charged here.
        self.held_charge = 0;
        let fits = self.make_room(incoming, incoming_key, at, caps)
            && self.used_bytes().saturating_add(incoming) <= caps.window_bytes;
        self.held_charge = held;
        if fits {
            for f in frags {
                self.push_frame(f, at, caps);
            }
        } else {
            // The views survive an overrun (they only give way for what the held frame needs). This also
            // covers the max-age path of `make_room`, which gives up without touching the views.
            self.overrun();
            self.trim_views(caps);
        }
        if self.wants_views() {
            for o in views {
                if let LiveOutput::Fragment(f) = o
                    && !self.push_view(f, at, caps)
                    && let Some(w) = self.writers.as_mut()
                {
                    // Not built: its mfhd number is given back, so the numbers readers see have no hole.
                    w.key.release_last_sequence();
                }
            }
        }
    }

    fn push_frame(&mut self, f: LiveFragment, at: MonoMs, caps: &Caps) {
        let size = buffer_charge(f.bytes.capacity());
        let ord = self.frames.next_ord();
        let tfdt = f.tfdt;
        if f.is_sync {
            self.prev_gop_ticks = if self.keys.is_empty() {
                0
            } else {
                tfdt.saturating_sub(self.gop_start_tfdt)
            };
            self.gop_start_tfdt = tfdt;
            self.keys.push_back(ord);
        }
        self.frames.push(Entry {
            frag: Arc::new(HubFragment::new(f, at)),
            size,
        });
        if self.keys.back() == Some(&ord) {
            self.apply_time_target(caps);
        }
        for c in self.subs.values().filter(|c| !c.keyframes) {
            c.notify.notify_one();
        }
    }

    /// After an overrun: the oldest views go until the views, the held frame and the parameter sets fit `W`.
    fn trim_views(&mut self, caps: &Caps) {
        while self.used_bytes() > caps.window_bytes && self.views.pop_front() {}
    }

    fn wants_views(&self) -> bool {
        self.subs.values().any(|c| c.keyframes && c.ended.is_none())
    }

    /// Stores a key view. It never evicts the current GOP: older views go first, then older GOPs; a view that
    /// still does not fit is not built (keyframes subscribers wait for the next one).
    fn push_view(&mut self, f: LiveFragment, at: MonoMs, caps: &Caps) -> bool {
        let size = buffer_charge(f.bytes.capacity());
        while self.views.entries.len() >= caps.max_entries && self.views.pop_front() {}
        while self.used_bytes().saturating_add(size) > caps.window_bytes {
            if self.views.pop_front() {
                continue;
            }
            if self.keys.len() >= 2 {
                self.evict_front_gop();
                continue;
            }
            return false;
        }
        self.views.push(Entry {
            frag: Arc::new(HubFragment::new(f, at)),
            size,
        });
        for c in self.subs.values().filter(|c| c.keyframes) {
            c.notify.notify_one();
        }
        true
    }

    fn evict_old_views(&mut self, now: MonoMs, caps: &Caps) {
        while let Some(front) = self.views.entries.front() {
            let age = now.as_millis().saturating_sub(front.frag.at().as_millis());
            if age <= caps.max_age_ms {
                break;
            }
            self.views.pop_front();
        }
    }

    /// Drops the oldest whole GOP. A lone GOP is dropped only when `incoming_key` closes it.
    fn evict_front_gop(&mut self) {
        let cut = self
            .keys
            .get(1)
            .copied()
            .unwrap_or_else(|| self.frames.next_ord());
        self.keys.pop_front();
        while self.frames.base_ord < cut && self.frames.pop_front() {}
        if self.frames.entries.is_empty() {
            self.keys.clear();
        }
    }

    /// Evicts before a push (ADR 0008 section 1: bytes, entries and age are checked on every push). Returns
    /// `false` when the current GOP alone breaks a bound: an overrun.
    fn make_room(&mut self, size: usize, incoming_key: bool, now: MonoMs, caps: &Caps) -> bool {
        // A GOP can be evicted when another one follows it, or when the incoming keyframe closes it.
        let evictable = |s: &Self| s.keys.len() >= 2 || (incoming_key && !s.keys.is_empty());
        while let Some(front) = self.frames.entries.front() {
            let age = now.as_millis().saturating_sub(front.frag.at().as_millis());
            if age <= caps.max_age_ms {
                break;
            }
            if !evictable(self) {
                return false;
            }
            self.evict_front_gop();
        }
        loop {
            let over_bytes = self.used_bytes().saturating_add(size) > caps.window_bytes;
            let over_entries =
                !self.frames.entries.is_empty() && self.frames.entries.len() >= caps.max_entries;
            if !over_bytes && !over_entries {
                return true;
            }
            if evictable(self) {
                self.evict_front_gop();
            } else if over_bytes
                && self
                    .used_bytes()
                    .saturating_sub(self.views.bytes)
                    .saturating_add(size)
                    <= caps.window_bytes
                && self.views.pop_front()
            {
                // The current GOP takes precedence over the key views (ADR 0008 section 1): when dropping
                // views is what lets it fit, the oldest go (also with an empty window). When it would not
                // fit even without them, the overrun is declared first and the views survive it. Dropping a
                // view cannot relieve the entry bound.
            } else {
                return false;
            }
        }
    }

    /// After a keyframe: drop the oldest GOP while the window without it still spans `window_min_ms` of
    /// media before the current GOP begins (a target below the cap, never a floor).
    fn apply_time_target(&mut self, caps: &Caps) {
        while self.keys.len() >= 2 {
            let (Some(second), Some(cur)) = (self.keys.get(1), self.keys.back()) else {
                break;
            };
            let (Some(s), Some(c)) = (self.frames.entry(*second), self.frames.entry(*cur)) else {
                break;
            };
            if c.frag.tfdt().saturating_sub(s.frag.tfdt()) >= caps.min_ticks {
                self.evict_front_gop();
            } else {
                break;
            }
        }
    }

    // ---- lag and stall ----

    /// The media time the current GOP spans, or the previous one's if longer.
    fn gop_ticks(&self, head_tfdt: u64) -> u64 {
        head_tfdt
            .saturating_sub(self.gop_start_tfdt)
            .max(self.prev_gop_ticks)
    }

    /// Applies the time rules to every subscriber: lag rule (a), the join burst bound and lag rule (b).
    pub(crate) fn evaluate(&mut self, now: MonoMs, caps: &Caps) {
        let threshold = LAG_FLOOR_TICKS.max(self.gop_ticks(self.frames.head_tfdt()));
        let (frames, views) = (&self.frames, &self.views);
        let mut lagged: Vec<u64> = Vec::new();
        for (id, c) in &mut self.subs {
            if c.ended.is_some() {
                continue;
            }
            let ring = if c.keyframes { views } else { frames };
            if !c.burst_done {
                if c.next_ord >= c.burst_end {
                    c.burst_done = true;
                } else if now.as_millis().saturating_sub(c.joined_at.as_millis()) > caps.burst_ms {
                    lagged.push(*id);
                    continue;
                }
            }
            if c.burst_done {
                // A cursor behind `base` has no unread entry here: `read` ends it (rule (a)).
                let head = ring.head_tfdt();
                let trail = ring
                    .entry(c.next_ord)
                    .map_or(0, |e| head.saturating_sub(e.frag.tfdt()));
                if trail > threshold {
                    let since = *c.over_since.get_or_insert(now);
                    if now.as_millis().saturating_sub(since.as_millis()) >= caps.persist_ms {
                        lagged.push(*id);
                    }
                } else {
                    c.over_since = None;
                }
            }
        }
        for id in lagged {
            if let Some(c) = self.subs.get_mut(&id) {
                c.ended = Some(LiveEndReason::Lagged);
                c.notify.notify_one();
            }
        }
    }

    /// The source stall rule shared by a tick, a publish-free join and the tick path.
    fn stall_check(&mut self, now: MonoMs, caps: &Caps) {
        if let Some(prev) = self.last_at
            && !self.stalled
            && now.as_millis().saturating_sub(prev.as_millis()) > caps.stall_ms
        {
            self.end_epoch(LiveEndReason::SourceLost);
            self.stalled = true;
        }
    }

    /// The timer-driven checks: a source stall ends the epoch, and the lag rules run (they otherwise run on
    /// every publish). Call it periodically; it is cheap.
    pub(crate) fn tick(&mut self, now: MonoMs, caps: &Caps) {
        if self.closed.is_some() {
            return;
        }
        self.stall_check(now, caps);
        self.evict_old_views(now, caps);
        self.evaluate(now, caps);
    }

    // ---- subscribing and reading ----

    pub(crate) fn join(
        &mut self,
        now: MonoMs,
        caps: &Caps,
        Joiner {
            keyframes,
            in_process,
        }: Joiner,
    ) -> Result<Joined, JoinError> {
        if self.closed.is_some() {
            return Err(JoinError::Closed);
        }
        if let Some(Sticky::BFrames) = self.sticky {
            return Err(JoinError::BFrames);
        }
        let viewers = self.subs.values().filter(|c| !c.in_process).count();
        if !in_process && viewers >= caps.max_subscribers {
            return Err(JoinError::Full(caps.max_subscribers));
        }
        // A join is an event of the hub too: if the source has been silent past the stall bound, that epoch
        // is dead; end it now, so the joiner is neither served it nor cut by a stall it never saw.
        self.stall_check(now, caps);
        let Some(init) = self.init.clone() else {
            return Err(JoinError::NotStarted);
        };
        let (next, start) = if keyframes {
            let next = self.views.next_ord();
            // The latest key view, or the next one.
            let start = if self.views.entries.is_empty() {
                next
            } else {
                next.saturating_sub(1)
            };
            (next, start)
        } else {
            let next = self.frames.next_ord();
            // The current GOP's keyframe, or the next fragment (which is then a keyframe: the hub drops
            // deltas while it waits for one).
            (next, self.keys.back().copied().unwrap_or(next))
        };
        let notify = Arc::new(Notify::new());
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.subs.insert(
            id,
            Cursor {
                keyframes,
                in_process,
                next_ord: start,
                joined_at: now,
                burst_end: next,
                burst_done: start >= next,
                over_since: None,
                ended: None,
                notify: Arc::clone(&notify),
            },
        );
        Ok(Joined { id, notify, init })
    }

    pub(crate) fn leave(&mut self, id: u64) {
        self.subs.remove(&id);
        // Key views are built only while a keyframes subscriber exists: the last one leaving frees them.
        if !self.subs.values().any(|c| c.keyframes) {
            self.views.clear();
            // The next keyframes subscriber starts a fresh key epoch (`mfhd` 1), also if it joins before
            // the next publish; `feed` does the same for a subscription that ended but was not dropped.
            if let Some(w) = self.writers.as_mut() {
                let _ = w.key.end_epoch();
            }
        }
    }

    /// The next item for cursor `id`, if one is ready.
    pub(crate) fn read(&mut self, id: u64) -> Option<HubItem> {
        let closed = self.closed;
        let Some(c) = self.subs.get_mut(&id) else {
            return Some(HubItem::End(closed.unwrap_or(LiveEndReason::Shutdown)));
        };
        if let Some(r) = c.ended {
            return Some(HubItem::End(r));
        }
        let ring = if c.keyframes {
            &self.views
        } else {
            &self.frames
        };
        if c.next_ord < ring.base_ord {
            c.ended = Some(LiveEndReason::Lagged);
            return Some(HubItem::End(LiveEndReason::Lagged));
        }
        let Some(e) = ring.entry(c.next_ord) else {
            // Drained: a closed hub ends the stream.
            return closed.map(HubItem::End);
        };
        let frag = Arc::clone(&e.frag);
        c.next_ord = c.next_ord.saturating_add(1);
        Some(HubItem::Fragment(frag))
    }
}
