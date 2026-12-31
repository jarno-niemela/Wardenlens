//! The rules of the event engine (ADR 0007 section 4, rules 1 to 7) applied to one key: `Shared`
//! holds what every key operation touches besides the key (the policy, `seq`, the id counter and
//! the counters). The [`Engine`](super::Engine) owns the keys and the deadline index.

use super::engine::{EngineCounters, EnginePolicy};
use super::engine_key::{DueKind, Hold, KeyState, MAX_PENDING, OpenEv, PendStop, Pending};
use super::{
    Change, EndReason, Event, EventEnd, EventId, EventKind, EventParts, EventSource, EventSources,
    MAX_EVENT_DURATION_MS, Transition, Verdict,
};
use crate::camera::CameraId;
use crate::time::UnixMs;

/// Everything about a key's identity that a transition needs.
#[derive(Clone, Copy)]
pub(super) struct Who<'a> {
    pub(super) camera: &'a CameraId,
    pub(super) kind: EventKind,
}

/// The parts of the engine that every key operation touches besides the key itself.
pub(super) struct Shared {
    pub(super) policy: EnginePolicy,
    pub(super) seq: u64,
    pub(super) next_id: Option<EventId>,
    pub(super) counters: EngineCounters,
}

/// Clamps an end time (ADR 0007 section 3): at or after the start, at most
/// [`MAX_EVENT_DURATION_MS`] after it, never past the largest `UnixMs`. Saturates, never fails.
pub(super) fn clamp_end(end_ms: i64, start: UnixMs) -> UnixMs {
    let s = start.as_i64();
    let e = end_ms
        .max(s)
        .min(s.saturating_add(MAX_EVENT_DURATION_MS))
        .min(UnixMs::MAX.as_i64());
    UnixMs::new(e).unwrap_or(start)
}

/// The wall time `ms` before `wall`, on the clock that shows `wall`; saturates at the smallest
/// `UnixMs`.
pub(super) fn wall_before(wall: UnixMs, ms: u64) -> UnixMs {
    let ms = i64::try_from(ms).unwrap_or(i64::MAX);
    UnixMs::new(wall.as_i64().saturating_sub(ms)).unwrap_or(UnixMs::MIN)
}

/// Whether `wall` is a value to which the wall clock is clamped when it shows a time outside 2000 to
/// 2099. It then says nothing about the time.
pub(super) fn is_clamp(wall: UnixMs) -> bool {
    wall == UnixMs::MIN || wall == UnixMs::MAX
}

impl Shared {
    pub(super) fn max_open_ms(&self) -> u64 {
        self.policy.max_open().as_millis()
    }

    pub(super) fn hold_ms(&self) -> u64 {
        self.policy.hold().as_millis()
    }

    /// Builds and appends one transition. `touched` is the wall time of the write; the stored
    /// `updated_at` is `max(touched, started_at)` so a backward wall step cannot break it.
    pub(super) fn emit(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        e: &OpenEv,
        change: Change,
        end: Option<(UnixMs, EndReason)>,
        touched: UnixMs,
    ) {
        let built = Event::new(EventParts {
            id: e.id,
            camera: who.camera.clone(),
            kind: who.kind,
            sources: e.seen,
            started_at: e.started,
            end: end.map_or(EventEnd::Open, |(at, reason)| EventEnd::Closed {
                at,
                reason,
            }),
            updated_at: touched.max(e.started),
            verdict: e.verdict,
        });
        match built {
            Ok(event) => {
                self.seq = self.seq.saturating_add(1);
                out.push(Transition {
                    seq: self.seq,
                    change,
                    event,
                });
            }
            Err(_) => {
                self.counters.invalid_transitions =
                    self.counters.invalid_transitions.saturating_add(1);
            }
        }
    }

    /// Opens `p` at instant `now`, with its original arrival as the start; false if the id space is
    /// exhausted.
    pub(super) fn open(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        p: &Pending,
        now: u64,
    ) -> bool {
        let Some(id) = self.next_id else {
            self.counters.dropped_ids_exhausted =
                self.counters.dropped_ids_exhausted.saturating_add(1);
            return false;
        };
        self.next_id = EventId::new(id.get().saturating_add(1)).ok();
        let e = OpenEv {
            id,
            seen: p.sources,
            started: p.started,
            started_mono: p.started_mono,
            opened_mono: now,
            hold: None,
            verdict: k.opening_verdict(now),
            second_look: false,
            complete: false,
            only_filter_off: false,
        };
        self.emit(out, who, &e, Change::Opened, None, p.started);
        k.ev = Some(e);
        true
    }

    /// Closes the key's open event, if any, at instant `now`, ending at `end_ms` clamped. An event
    /// that waited for a token may have a deadline from before its open; it closes at its open.
    pub(super) fn close(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        end_ms: i64,
        reason: EndReason,
        now: u64,
    ) {
        if let Some(mut e) = k.ev.take() {
            let end = clamp_end(end_ms, e.started);
            let now = now.max(e.opened_mono);
            k.settle_at_close(&mut e, now);
            self.emit(out, who, &e, Change::Closed, Some((end, reason)), end);
            if Verdict::applies_to(who.kind) {
                self.keep(out, who, k, e, (end, reason), now);
            }
        }
    }

    /// Handles the key's earliest deadline `due`, at instant `d`, which is `wall` on the wall clock of
    /// the input that fires it; `None` if that clock is broken.
    pub(super) fn on_due(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        (wall, d): (Option<UnixMs>, u64),
        due: DueKind,
    ) {
        let hold = self.hold_ms();
        match (due, k.ev.as_ref().and_then(|e| e.hold)) {
            (DueKind::Lease, _) => self.on_verdict_due(out, who, k, d, true),
            (DueKind::Verdict, _) => self.on_verdict_due(out, who, k, d, false),
            (DueKind::Unjudged, _) => self.end_complete(out, who, k, d),
            // The activity had ended: stopped at the stop's wall time, no latch (S3b).
            (DueKind::Hold | DueKind::Max, Some(h)) => {
                self.close(out, who, k, h.stop_wall.as_i64(), EndReason::Stopped, d);
            }
            (DueKind::Hold | DueKind::Max, None) => {
                let started = k.ev.as_ref().map(|e| e.started.as_i64());
                // Still-active sources are latched: one truncated event, not one per max_open (rule 5).
                let newly = k.active;
                k.latched |= k.active;
                k.active = 0;
                let end = started
                    .unwrap_or(0)
                    .saturating_add(i64::try_from(self.max_open_ms()).unwrap_or(i64::MAX));
                self.close(out, who, k, end, EndReason::MaxDuration, d);
                // An event that is filtered, or would be, does not silence its sources (ADR 0017 section 6).
                self.latched_by_last(out, who, k, newly, (wall, d));
                self.counters.latches_set = self
                    .counters
                    .latches_set
                    .saturating_add(u64::from((newly & k.latched).count_ones()));
            }
            (DueKind::Token, _) => {
                k.take(d); // at the token's own instant
                let Some(p) = k.pending.pop_front() else {
                    return;
                };
                if !self.open(out, who, k, &p, d) {
                    return;
                }
                match p.stop {
                    Some(PendStop::Lost { wall }) => {
                        self.close(out, who, k, wall.as_i64(), EndReason::SourceLost, d);
                    }
                    Some(PendStop::Inactive { wall, mono }) => {
                        if let Some(e) = &mut k.ev {
                            e.hold = Some(Hold {
                                deadline: mono.saturating_add(hold),
                                stop_wall: wall,
                            });
                        }
                    }
                    None => {}
                }
            }
        }
    }

    /// Rule 1.
    pub(super) fn active(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        src: EventSource,
        wall: UnixMs,
        m: u64,
    ) {
        if k.latched & src.source_bit() == 0 {
            self.activity(out, who, k, EventSources::of(src), wall, m);
        }
    }

    /// Activity of `sources`, none of them latched, from `wall` and `m` on: it joins the open event
    /// or the newest waiting one, or it opens an event, now or with the next token.
    pub(super) fn activity(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        sources: EventSources,
        wall: UnixMs,
        m: u64,
    ) {
        k.active |= sources.bits();
        let hold = self.hold_ms();
        let is_analysed = m < k.lease_end();
        if let Some(e) = &mut k.ev {
            e.hold = None;
            let seen = e.seen.union(sources);
            if seen != e.seen {
                e.seen = seen;
                e.settle_after_join(is_analysed);
                let snapshot = e.clone();
                self.emit(out, who, &snapshot, Change::Updated, None, wall);
            }
        } else if !k.pending.is_empty() {
            let full = k.pending.len() >= MAX_PENDING;
            let Some(last) = k.pending.back_mut() else {
                return;
            };
            let flap = matches!(last.stop, Some(PendStop::Inactive { mono, .. })
                if m.saturating_sub(mono) < hold);
            if last.stop.is_none() {
                last.sources = last.sources.union(sources); // same activity
            } else if flap {
                last.sources = last.sources.union(sources); // within the hold of the stop (a lost stop is final)
                last.stop = None;
            } else if full {
                last.sources = last.sources.union(sources); // no free entry: coalesced, counted
                last.stop = None;
                self.counters.coalesced_opens = self.counters.coalesced_opens.saturating_add(1);
            } else {
                k.pending.push_back(new_pending(sources, wall, m)); // a new activity gets its own entry
                self.counters.pending_opens = self.counters.pending_opens.saturating_add(1);
            }
        } else if k.take(m) {
            self.open(out, who, k, &new_pending(sources, wall, m), m);
        } else {
            k.pending.push_back(new_pending(sources, wall, m));
            self.counters.pending_opens = self.counters.pending_opens.saturating_add(1);
        }
    }

    /// Rule 2.
    pub(super) fn inactive(&mut self, k: &mut KeyState, src: EventSource, wall: UnixMs, m: u64) {
        let bit = src.source_bit();
        if k.latched & bit != 0 {
            k.latched &= !bit;
            return;
        }
        k.active &= !bit;
        if k.active != 0 {
            return;
        }
        let hold = self.hold_ms();
        if let Some(e) = &mut k.ev {
            if e.hold.is_none() {
                e.hold = Some(Hold {
                    deadline: m.saturating_add(hold),
                    stop_wall: wall,
                });
            }
        } else if let Some(p) = k.pending.back_mut()
            && p.stop.is_none()
        {
            p.stop = Some(PendStop::Inactive { wall, mono: m });
        }
    }

    /// Rule 6, for one key.
    pub(super) fn lost(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        src: EventSource,
        wall: UnixMs,
        m: u64,
    ) {
        let bit = src.source_bit();
        k.latched &= !bit;
        if k.is_holding() {
            return; // the hold completes as `stopped`
        }
        k.active &= !bit;
        if k.active != 0 {
            return;
        }
        if k.ev.is_some() {
            self.close(out, who, k, wall.as_i64(), EndReason::SourceLost, m);
        } else if let Some(p) = k.pending.back_mut()
            && p.stop.is_none()
        {
            p.stop = Some(PendStop::Lost { wall });
        }
    }
}

fn new_pending(sources: EventSources, wall: UnixMs, m: u64) -> Pending {
    Pending {
        started: wall,
        started_mono: m,
        sources,
        stop: None,
    }
}

impl core::fmt::Debug for Shared {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.debug_struct("Shared")
            .field("seq", &self.seq)
            .field("counters", &self.counters)
            .finish_non_exhaustive()
    }
}
