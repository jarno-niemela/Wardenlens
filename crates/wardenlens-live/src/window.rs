//! The shared retained window and its cursors (ADR 0008 section 1). The window is the only store of frame
//! data: a deque of entries under one mutex, read through per-subscriber cursors. Nothing is queued per
//! subscriber, so memory is bounded by the window cap whatever the subscriber count.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use tokio::sync::Notify;
use wardenlens_core::live::LiveEndReason;
use wardenlens_core::recording::MediaClock;
use wardenlens_core::time::MonoMs;
use wardenlens_core::video::{Frame, H264Params};

use crate::hub::{HubItem, LiveFrame};
use crate::limits::{Caps, FRAME_OVERHEAD_BYTES, LAG_FLOOR_TICKS, MAX_PARAM_SET_BYTES};

/// One retained frame. `ord` of an entry is `base_ord` plus its index; it grows by one per retained entry
/// for the life of the hub, so a cursor that fell behind `base_ord` is detectable (lag rule (a)).
struct Entry {
    live: Arc<LiveFrame>,
    /// The bytes charged against the window.
    size: usize,
    /// Media time (90 kHz ticks) in the epoch's `MediaClock`.
    dts: u64,
}

/// One subscriber's cursor: everything it owns is a handful of integers, never a frame.
pub(crate) struct Cursor {
    next_ord: u64,
    params_sent: bool,
    /// The `seq` of the last frame handed out; a larger gap to the next one is reported as `Skipped`.
    last_seq: Option<u64>,
    joined_at: MonoMs,
    /// The window head (`next_ord`) at join: the join burst is over once the cursor has reached it.
    burst_end: u64,
    burst_done: bool,
    /// Since when the trail has exceeded the lag threshold without a break.
    over_since: Option<MonoMs>,
    pub(crate) ended: Option<LiveEndReason>,
    skipped_total: u64,
    pub(crate) notify: Arc<Notify>,
}

pub(crate) struct State {
    /// `Some(reason)` once closed: readers drain the window, then end with `reason`.
    pub(crate) closed: Option<LiveEndReason>,
    pub(crate) seq: u64,
    /// The parameter sets in force, kept across every epoch end except a parameter change.
    params: Option<Arc<H264Params>>,
    /// Counts epoch ends (and starts at 0).
    epoch: u64,
    clock: MediaClock,
    /// The epoch's first keyframe was seen: the clock runs.
    clock_started: bool,
    /// Dropping frames until a keyframe: before the first one, after a loss, after an overrun or epoch end.
    waiting_key: bool,
    entries: VecDeque<Entry>,
    base_ord: u64,
    /// The `ord` of every keyframe in the window, oldest first; the window always starts at one.
    keys: VecDeque<u64>,
    bytes: usize,
    gop_start_dts: u64,
    prev_gop_ticks: u64,
    last_at: Option<MonoMs>,
    /// The latest stamp handed out; `last_at` mirrors it once a frame was accepted.
    last_stamp: MonoMs,
    /// A stall already ended the epoch and no frame arrived since.
    stalled: bool,
    subs: BTreeMap<u64, Cursor>,
    next_id: u64,
}

/// Why a join was refused.
pub(crate) enum JoinError {
    Full(usize),
    Closed,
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

/// The bytes a frame is charged against the window: its buffer **capacity** (what is really held) plus the
/// fixed per-frame overhead. Its parameter sets are not in the frame (the hub stores them once).
pub(crate) fn charge(frame: &Frame) -> usize {
    frame.data.capacity().saturating_add(FRAME_OVERHEAD_BYTES)
}

impl State {
    pub(crate) fn new() -> Self {
        Self {
            closed: None,
            seq: 0,
            params: None,
            epoch: 0,
            clock: MediaClock::default(),
            clock_started: false,
            waiting_key: true,
            entries: VecDeque::new(),
            base_ord: 0,
            keys: VecDeque::new(),
            bytes: 0,
            gop_start_dts: 0,
            prev_gop_ticks: 0,
            last_at: None,
            last_stamp: MonoMs::from_millis(0),
            stalled: false,
            subs: BTreeMap::new(),
            next_id: 0,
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

    /// Bytes charged against `W`: every entry plus the parameter sets.
    pub(crate) fn used_bytes(&self) -> usize {
        self.bytes
            .saturating_add(charge_params(self.params.as_ref()))
    }

    /// The stamp for a frame read at `read`: never earlier than the previous stamp.
    pub(crate) fn clamp_stamp(&self, read: MonoMs) -> MonoMs {
        self.last_stamp.max(read)
    }

    pub(crate) fn retained_entries(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn epoch(&self) -> u64 {
        self.epoch
    }

    pub(crate) fn subscriber_count(&self) -> usize {
        self.subs.len()
    }

    // ---- ending ----

    fn end_all(&mut self, reason: LiveEndReason) {
        for c in self.subs.values_mut() {
            if c.ended.is_none() {
                c.ended = Some(reason);
            }
            c.notify.notify_one();
        }
    }

    fn clear_window(&mut self) {
        self.base_ord = self.next_ord();
        self.entries.clear();
        self.keys.clear();
        self.bytes = 0;
        self.waiting_key = true;
    }

    /// Epoch end: every subscriber ends with `reason`, the window is cleared, the media clock is new, the
    /// next epoch starts at the next keyframe. The parameter sets are kept (the caller replaces them for a
    /// parameter change).
    fn end_epoch(&mut self, reason: LiveEndReason) {
        self.end_all(reason);
        self.clear_window();
        self.clock = MediaClock::default();
        self.clock_started = false;
        self.epoch = self.epoch.saturating_add(1);
    }

    /// A GOP overrun: only the all-frames cursors end (`restarted`), the epoch and its clock continue.
    fn overrun(&mut self) {
        self.end_all(LiveEndReason::Restarted);
        self.clear_window();
    }

    pub(crate) fn close(&mut self, reason: LiveEndReason) {
        if self.closed.is_none() {
            self.closed = Some(reason);
        }
        for c in self.subs.values() {
            c.notify.notify_one();
        }
    }

    // ---- publishing ----

    /// One frame arrives. See the module documentation of the crate for the rules this applies. The timer
    /// rules run on **every** publish, also for a frame that is dropped (a loss, an overrun, rejected params).
    pub(crate) fn publish(&mut self, frame: Frame, at: MonoMs, caps: &Caps) {
        if self.closed.is_some() {
            return;
        }
        self.accept(frame, at, caps);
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

        let incoming = frame.params.take();
        if let Some(p) = &incoming
            && (p.sps.len() > MAX_PARAM_SET_BYTES
                || p.pps.len() > MAX_PARAM_SET_BYTES
                || params_charge(p) > caps.window_bytes)
        {
            // Hostile or broken (a buffer capacity counts too: `W` is a hard cap): the frame is not stored,
            // the old parameters no longer describe the stream.
            self.end_epoch(LiveEndReason::Restarted);
            self.params = None;
            return;
        }
        if let Some(p) = incoming
            && self.params.as_deref() != Some(&p)
        {
            if self.params.is_some() || !self.entries.is_empty() {
                // A parameter change (also the first parameters of a stream already running without):
                // MSE cannot change them mid-stream.
                self.end_epoch(LiveEndReason::Restarted);
            }
            self.params = Some(Arc::new(p));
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
        if !self.make_room(size, key, at, caps) {
            self.overrun();
            return;
        }
        let ord = self.next_ord();
        if key {
            self.prev_gop_ticks = if self.keys.is_empty() {
                0
            } else {
                dts.saturating_sub(self.gop_start_dts)
            };
            self.gop_start_dts = dts;
            self.keys.push_back(ord);
        }
        let live = Arc::new(LiveFrame::new(self.seq, at, dts, frame));
        self.bytes = self.bytes.saturating_add(size);
        self.entries.push_back(Entry { live, size, dts });
        if key {
            self.apply_time_target(caps);
        }
        for c in self.subs.values() {
            c.notify.notify_one();
        }
    }

    /// Drops the oldest whole GOP. A lone GOP is dropped only when `incoming_key` closes it.
    fn evict_front_gop(&mut self) {
        let cut = self.keys.get(1).copied().unwrap_or_else(|| self.next_ord());
        self.keys.pop_front();
        while self.base_ord < cut {
            let Some(e) = self.entries.pop_front() else {
                break;
            };
            self.bytes = self.bytes.saturating_sub(e.size);
            self.base_ord = self.base_ord.saturating_add(1);
        }
        if self.entries.is_empty() {
            self.keys.clear();
            self.bytes = 0;
        }
    }

    /// Evicts before a push (ADR 0008 section 1: bytes, entries and age are checked on every push). Returns
    /// `false` when the current GOP alone breaks a bound: an overrun.
    fn make_room(&mut self, size: usize, incoming_key: bool, now: MonoMs, caps: &Caps) -> bool {
        // A GOP can be evicted when another one follows it, or when the incoming keyframe closes it.
        let evictable = |s: &Self| s.keys.len() >= 2 || (incoming_key && !s.keys.is_empty());
        while let Some(front) = self.entries.front() {
            let age = now.as_millis().saturating_sub(front.live.at().as_millis());
            if age <= caps.max_age_ms {
                break;
            }
            if !evictable(self) {
                return false;
            }
            self.evict_front_gop();
        }
        while !self.entries.is_empty()
            && (self.used_bytes().saturating_add(size) > caps.window_bytes
                || self.entries.len() >= caps.max_entries)
        {
            if !evictable(self) {
                return false;
            }
            self.evict_front_gop();
        }
        true
    }

    /// After a keyframe: drop the oldest GOP while the window without it still spans `window_min_ms` of
    /// media before the current GOP begins (a target below the cap, never a floor).
    fn apply_time_target(&mut self, caps: &Caps) {
        while self.keys.len() >= 2 {
            let (Some(second), Some(cur)) = (self.keys.get(1), self.keys.back()) else {
                break;
            };
            let (Some(s), Some(c)) = (self.entry(*second), self.entry(*cur)) else {
                break;
            };
            if c.dts.saturating_sub(s.dts) >= caps.min_ticks {
                self.evict_front_gop();
            } else {
                break;
            }
        }
    }

    // ---- lag and stall ----

    /// The media time the current GOP spans, or the previous one's if longer.
    fn gop_ticks(&self, head_dts: u64) -> u64 {
        head_dts
            .saturating_sub(self.gop_start_dts)
            .max(self.prev_gop_ticks)
    }

    /// Applies the time rules to every subscriber: lag rule (a), the join burst bound and lag rule (b).
    pub(crate) fn evaluate(&mut self, now: MonoMs, caps: &Caps) {
        let head_dts = self.entries.back().map_or(0, |e| e.dts);
        let threshold = LAG_FLOOR_TICKS.max(self.gop_ticks(head_dts));
        let base = self.base_ord;
        let mut lagged: Vec<u64> = Vec::new();
        for (id, c) in &mut self.subs {
            if c.ended.is_some() {
                continue;
            }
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
                let unread = c
                    .next_ord
                    .checked_sub(base)
                    .and_then(|i| usize::try_from(i).ok())
                    .and_then(|i| self.entries.get(i))
                    .map(|e| e.dts);
                let trail = unread.map_or(0, |d| head_dts.saturating_sub(d));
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

    /// The timer-driven checks: a source stall ends the epoch, and the lag rules run (they otherwise run on
    /// every publish). Call it periodically; it is cheap.
    pub(crate) fn tick(&mut self, now: MonoMs, caps: &Caps) {
        if self.closed.is_some() {
            return;
        }
        if let Some(prev) = self.last_at
            && !self.stalled
            && now.as_millis().saturating_sub(prev.as_millis()) > caps.stall_ms
        {
            self.end_epoch(LiveEndReason::SourceLost);
            self.stalled = true;
        }
        self.evaluate(now, caps);
    }

    // ---- subscribing and reading ----

    pub(crate) fn join(
        &mut self,
        now: MonoMs,
        caps: &Caps,
    ) -> Result<(u64, Arc<Notify>), JoinError> {
        if self.closed.is_some() {
            return Err(JoinError::Closed);
        }
        if self.subs.len() >= caps.max_subscribers {
            return Err(JoinError::Full(caps.max_subscribers));
        }
        // A join is an event of the hub too: if the source has been silent past the stall bound, that epoch
        // is dead; end it now, so the joiner is neither served it nor cut by a stall it never saw.
        if let Some(prev) = self.last_at
            && !self.stalled
            && now.as_millis().saturating_sub(prev.as_millis()) > caps.stall_ms
        {
            self.end_epoch(LiveEndReason::SourceLost);
            self.stalled = true;
        }
        let next = self.next_ord();
        // The current GOP's keyframe, or the next frame (which is then a keyframe: the hub drops deltas
        // while it waits for one).
        let start = self.keys.back().copied().unwrap_or(next);
        let notify = Arc::new(Notify::new());
        let id = self.next_id;
        self.next_id = self.next_id.saturating_add(1);
        self.subs.insert(
            id,
            Cursor {
                next_ord: start,
                params_sent: false,
                last_seq: None,
                joined_at: now,
                burst_end: next,
                burst_done: start >= next,
                over_since: None,
                ended: None,
                skipped_total: 0,
                notify: Arc::clone(&notify),
            },
        );
        Ok((id, notify))
    }

    pub(crate) fn leave(&mut self, id: u64) {
        self.subs.remove(&id);
    }

    pub(crate) fn skipped_total(&self, id: u64) -> u64 {
        self.subs.get(&id).map_or(0, |c| c.skipped_total)
    }

    /// The next item for cursor `id`, if one is ready.
    pub(crate) fn read(&mut self, id: u64) -> Option<HubItem> {
        let closed = self.closed;
        let base = self.base_ord;
        let next = self.next_ord();
        let seq = self.seq;
        let params = self.params.clone();
        let c = self.subs.get_mut(&id);
        let Some(c) = c else {
            return Some(HubItem::End(closed.unwrap_or(LiveEndReason::Shutdown)));
        };
        if let Some(r) = c.ended {
            return Some(HubItem::End(r));
        }
        if c.next_ord < base {
            c.ended = Some(LiveEndReason::Lagged);
            return Some(HubItem::End(LiveEndReason::Lagged));
        }
        if c.next_ord >= next {
            let r = closed?;
            // Drained: report what was dropped after the last frame before the end.
            if let Some(last) = c.last_seq {
                let pending = seq.saturating_sub(last);
                if pending > 0 {
                    c.last_seq = Some(seq);
                    c.skipped_total = c.skipped_total.saturating_add(pending);
                    return Some(HubItem::Skipped { frames: pending });
                }
            }
            return Some(HubItem::End(r));
        }
        if !c.params_sent {
            c.params_sent = true;
            if let Some(p) = params {
                return Some(HubItem::Params(p));
            }
        }
        let idx = usize::try_from(c.next_ord.saturating_sub(base)).ok()?;
        let live = Arc::clone(&self.entries.get(idx)?.live);
        if let Some(last) = c.last_seq {
            let missing = live.seq().saturating_sub(last).saturating_sub(1);
            if missing > 0 {
                c.last_seq = Some(live.seq().saturating_sub(1));
                c.skipped_total = c.skipped_total.saturating_add(missing);
                return Some(HubItem::Skipped { frames: missing });
            }
        }
        c.last_seq = Some(live.seq());
        c.next_ord = c.next_ord.saturating_add(1);
        Some(HubItem::Frame(live))
    }
}
