//! The verdict part of the event engine (ADR 0017 section 6): the analysis lease, the deadlines of
//! a pending verdict, the closed events kept for a late verdict, and what a stop does to them.
//!
//! Fail open: whatever ends without a judgement ends as `Verdict::None`, which is shown.

use super::engine::{Engine, sync};
use super::engine_key::{DueKind, KeyState, OpenEv};
use super::engine_rules::{Shared, Who};
use super::verdict::JUDGED_KIND;
use super::{Arrival, Change, EndReason, EventId, EventSources, OpenTimes, Transition, Verdict};
use crate::camera::CameraId;
use crate::time::{MonoMs, UnixMs};

/// How long the newest valid frame keeps the analysis of its camera alive.
const LEASE_MS: u64 = 5_000;
/// A pending verdict becomes `None` this long after the open. The judge gives up then, too.
pub(crate) const PENDING_MS: u64 = 10_000;
/// The same with a second look running.
const SECOND_LOOK_MS: u64 = 30_000;
/// When video arrives again, a valid frame must come within this time, or no evidence is complete any more.
/// One warm-up of 5 s fits in, a second one does not.
const UNJUDGED_MS: u64 = 10_000;
/// How long a closed event is kept for a late verdict.
pub(crate) const KEEP_MS: u64 = 30_000;
/// Closed events kept per camera. The open limit allows 10 + 3 opens in [`KEEP_MS`] and one event
/// was open before, so the engine's own policy never needs more.
const MAX_KEPT: usize = 14;
/// An event closes as filtered only if the newest valid frame is at most this old. The judge asks for
/// the same.
pub(crate) const FRESH_MS: u64 = 2_000;

/// A closed event that a late verdict may still change.
#[derive(Debug, Clone)]
pub(super) struct Kept {
    ev: OpenEv,
    end: (UnixMs, EndReason),
    until: u64,
    /// Whether the newest valid frame was fresh at the close: without it no late verdict may hide
    /// the event.
    fresh: bool,
    /// The sources that this event's `max_duration` close latched.
    latched: u8,
}

/// What the judge says of an event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Word {
    /// `complete`: the judge has seen all there is.
    Judged { verdict: Verdict, complete: bool },
    /// It is shown only because the user does not want filtering, so its evidence is never complete.
    FilterOff,
}

impl Word {
    const fn verdict(self) -> Verdict {
        match self {
            Self::Judged { verdict, .. } => verdict,
            Self::FilterOff => Verdict::None,
        }
    }
}

impl Kept {
    /// Whether the event is still kept at `now`. A pending one stays until its own deadline, which is
    /// never later, has made it `None`.
    fn is_kept(&self, now: u64) -> bool {
        now < self.until || self.ev.verdict == Verdict::Pending
    }
}

/// What asking for a verdict did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Turn {
    Unchanged,
    Changed,
    Refused,
}

impl OpenEv {
    /// Asks for verdict `to`. The only place that changes the verdict of an event after its open.
    fn turn(&mut self, to: Verdict) -> Turn {
        self.only_filter_off = false;
        if self.verdict == to {
            // `Pending` again is how the judge says that a second look is running; for any other
            // verdict, which never becomes `Pending` again, the mark means nothing.
            self.second_look = true;
            Turn::Unchanged
        } else if self.verdict.may_become(to) {
            self.verdict = to;
            Turn::Changed
        } else {
            Turn::Refused
        }
    }

    /// True while a lost analysis would change the verdict, or what follows at `max_open`.
    fn needs_analysis(&self) -> bool {
        let is_lost = self.verdict.may_become(Verdict::None) && !self.stays_filtered();
        is_lost || self.only_filter_off
    }

    /// Another source has joined, so complete evidence keeps nothing any more. If the lease is over, the
    /// event is shown at once.
    pub(super) fn settle_after_join(&mut self, is_analysed: bool) {
        if !is_analysed && self.needs_analysis() {
            self.turn(Verdict::None);
        }
    }

    /// Whether the event stays filtered without the analysis (ADR 0019 section 4): only the analysis
    /// reported it, so nobody says that something went on after its last frame, and the evidence up to
    /// there is complete. A source that joins later ends this.
    fn stays_filtered(&self) -> bool {
        self.complete && self.seen.is_only_analysis() && self.verdict.filter_reason().is_some()
    }

    /// Whether the event must not silence its sources: it is hidden, or only the user's switch shows it.
    fn silences_nobody(&self) -> bool {
        self.verdict.filter_reason().is_some() || self.only_filter_off
    }

    /// Notes what else the judge said with a verdict, after asking for that made `turn` of it. `was`: only the switch
    /// showed the event before.
    fn heed(&mut self, word: Word, turn: Turn, was: bool) {
        self.complete =
            matches!(word, Word::Judged { complete: true, .. }) && turn != Turn::Refused;
        self.only_filter_off = word == Word::FilterOff && (turn == Turn::Changed || was);
    }

    /// When a pending verdict runs out; `None` for any other verdict.
    fn verdict_deadline(&self) -> Option<u64> {
        let wait = if self.second_look {
            SECOND_LOOK_MS
        } else {
            PENDING_MS
        };
        (self.verdict == Verdict::Pending).then(|| self.opened_mono.saturating_add(wait))
    }

    /// The wall time of monotonic instant `mono`, counted from the event's start, for a change that
    /// no input's wall time belongs to.
    fn wall_at(&self, mono: u64) -> UnixMs {
        let after = i64::try_from(mono.saturating_sub(self.started_mono)).unwrap_or(i64::MAX);
        let wall = self.started.as_i64().saturating_add(after);
        UnixMs::new(wall).unwrap_or(UnixMs::MAX)
    }
}

impl KeyState {
    /// The first instant at which the analysis counts as lost.
    pub(super) fn lease_end(&self) -> u64 {
        self.frame.map_or(0, |frame| frame.saturating_add(LEASE_MS))
    }

    /// The verdict an event opens with at instant `now`.
    pub(super) fn opening_verdict(&self, now: u64) -> Verdict {
        if now < self.lease_end() {
            Verdict::Pending
        } else {
            Verdict::None
        }
    }

    /// The earliest verdict timer: the end of the lease while an event depends on it, the deadline of
    /// a pending verdict, or that of video that nobody judges while complete evidence hides an event.
    pub(super) fn verdict_due(&self) -> Option<(u64, DueKind)> {
        let held = || self.kept.iter().map(|k| &k.ev).chain(&self.ev);
        let lease = held()
            .any(OpenEv::needs_analysis)
            .then(|| (self.lease_end(), DueKind::Lease));
        let pending = held()
            .filter_map(OpenEv::verdict_deadline)
            .min()
            .map(|deadline| (deadline, DueKind::Verdict));
        let unjudged = self.unjudged.filter(|_| held().any(OpenEv::stays_filtered));
        let unjudged = unjudged.map(|since| (since.saturating_add(UNJUDGED_MS), DueKind::Unjudged));
        lease.into_iter().chain(pending).chain(unjudged).min()
    }

    /// Drops the kept events whose time is over at `now`, with the verdict they have. Not a timer:
    /// nothing is emitted, so it is enough to do it before the kept events are used.
    pub(super) fn forget_kept(&mut self, now: u64) {
        self.kept.retain(|k| k.is_kept(now));
    }

    /// Whether the key holds event `id` at `now`, open or kept after its close.
    pub(super) fn holds(&self, id: EventId, now: u64) -> bool {
        self.ev.as_ref().is_some_and(|e| e.id == id)
            || self.kept.iter().any(|k| k.ev.id == id && k.is_kept(now))
    }

    /// The analysis saw a valid frame that arrived at `frame`; the newest one counts. The video goes on,
    /// so no evidence is complete any more.
    pub(super) fn saw_frame(&mut self, frame: u64) {
        self.frame = self.frame.max(Some(frame));
        self.unjudged = None;
        self.forget_complete();
    }

    fn forget_complete(&mut self) {
        for e in self.kept.iter_mut().map(|k| &mut k.ev).chain(&mut self.ev) {
            e.complete = false;
        }
    }

    /// Whether the newest valid frame is at most [`FRESH_MS`] old at `now`.
    fn is_fresh(&self, now: u64) -> bool {
        self.frame
            .is_some_and(|frame| now.saturating_sub(frame) <= FRESH_MS)
    }

    /// Whether the verdict of `e` can stand when it closes at `now`: a filtered one only with a fresh
    /// frame or complete evidence, a pending one only while the lease runs.
    fn stands_at_close(&self, e: &OpenEv, now: u64) -> bool {
        match e.verdict {
            Verdict::Filtered(_) => self.is_fresh(now) || e.stays_filtered(),
            Verdict::Pending => now < self.lease_end(),
            Verdict::None | Verdict::Real => true,
        }
    }

    /// Settles the verdict of `e` for its close at `now`; the `Closed` transition carries it.
    pub(super) fn settle_at_close(&self, e: &mut OpenEv, now: u64) {
        if !self.stands_at_close(e, now) {
            e.turn(Verdict::None);
        }
        e.only_filter_off &= self.is_fresh(now);
    }
}

impl Shared {
    /// Asks for verdict `to` on `e` and emits the one `Updated` of a change. The end of a closed
    /// event is passed through, and its `updated_at` is never before it.
    fn change_verdict(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        e: &mut OpenEv,
        end: Option<(UnixMs, EndReason)>,
        to: Verdict,
        touched: UnixMs,
    ) -> Turn {
        let turn = e.turn(to);
        if turn == Turn::Changed {
            let touched = end.map_or(touched, |(at, _)| touched.max(at));
            self.emit(out, who, e, Change::Updated, end, touched);
        }
        turn
    }

    /// Handles a verdict timer of the key at instant `d`: `None` for every event that depends on the
    /// lost analysis, or for the pending ones whose deadline has come.
    ///
    /// `Engine::expire` ends only because of this: afterwards no held event may still ask for a
    /// verdict timer at or before `d`, so the filter here is the condition that armed the timer.
    pub(super) fn on_verdict_due(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        d: u64,
        lease: bool,
    ) {
        k.forget_kept(d);
        let over = |e: &OpenEv| {
            (lease && e.needs_analysis()) || e.verdict_deadline().is_some_and(|due| due <= d)
        };
        for Kept { ev, end, .. } in k.kept.iter_mut().filter(|kept| over(&kept.ev)) {
            let touched = ev.wall_at(d);
            self.change_verdict(out, who, ev, Some(*end), Verdict::None, touched);
        }
        if let Some(e) = k.ev.as_mut().filter(|e| over(e)) {
            let touched = e.wall_at(d);
            self.change_verdict(out, who, e, None, Verdict::None, touched);
        }
    }

    /// The evidence of an event may have ceased to be complete at instant `now`. If the lease is over by
    /// then, whatever depended on it alone is shown at once: its timer would lie in the past.
    fn settle_without_lease(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        now: u64,
    ) {
        if now >= k.lease_end() {
            self.on_verdict_due(out, who, k, now, true);
        }
    }

    /// From instant `now` on no evidence is complete: whoever is in the video now, nobody has seen him.
    pub(super) fn end_complete(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        now: u64,
    ) {
        k.forget_complete();
        self.settle_without_lease(out, who, k, now);
    }

    /// Applies what the judge said of event `id` of the key, open or kept, that arrived at `now`.
    pub(super) fn judge(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        id: EventId,
        word: Word,
        (wall, now): (UnixMs, u64),
    ) {
        k.forget_kept(now);
        let to = word.verdict();
        let turn = if let Some(e) = k.ev.as_mut().filter(|e| e.id == id) {
            let was = e.only_filter_off;
            let turn = self.change_verdict(out, who, e, None, to, wall);
            e.heed(word, turn, was);
            Some(turn)
        } else if let Some(kept) = k.kept.iter_mut().find(|kept| kept.ev.id == id) {
            let hide = to.filter_reason().is_some();
            if hide && !kept.fresh && kept.ev.verdict != to {
                kept.ev.complete = false;
                Some(Turn::Refused)
            } else {
                let was = kept.ev.only_filter_off;
                let turn = self.change_verdict(out, who, &mut kept.ev, Some(kept.end), to, wall);
                kept.ev.heed(word, turn, was);
                let only_switch_shows = word == Word::FilterOff && kept.fresh;
                if (hide || only_switch_shows) && turn == Turn::Changed {
                    let (latched, end) = (kept.latched, kept.end.0);
                    self.unlatch(out, who, k, latched, wall.max(end), now);
                }
                Some(turn)
            }
        } else {
            None
        };
        self.settle_without_lease(out, who, k, now);
        let c = &mut self.counters;
        match turn {
            Some(Turn::Unchanged | Turn::Changed) => {}
            Some(Turn::Refused) => c.verdicts_refused = c.verdicts_refused.saturating_add(1),
            None => c.verdicts_unknown_event = c.verdicts_unknown_event.saturating_add(1),
        }
    }

    /// The event that closed last, at instant `d`, latched `sources`. If it is filtered, or would be, they
    /// are released at once; otherwise a late `filtered` within its 30 s releases them.
    ///
    /// `wall` is `d` on the clock of the input that fired the close, not the stored end, which is
    /// counted from the old start: a step of the wall clock would never heal in endless motion. It is
    /// `None` if that clock is broken; then the stored end is the better start, because an event of the
    /// year 2000 is pruned at once.
    pub(super) fn latched_by_last(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        sources: u8,
        (wall, d): (Option<UnixMs>, u64),
    ) {
        let Some(kept) = k.kept.back_mut() else {
            return; // not a judged kind
        };
        if kept.ev.silences_nobody() {
            // It was judged after its open, so `d` is after the open too.
            let start = wall.unwrap_or(kept.end.0);
            self.unlatch(out, who, k, sources, start, d);
        } else {
            kept.latched = sources;
        }
    }

    /// The event that latched `latched` is hidden now, or would be, and so must not silence a source:
    /// those still latched count as active again from `now`.
    fn unlatch(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        latched: u8,
        wall: UnixMs,
        now: u64,
    ) {
        let still = latched & k.latched;
        k.latched &= !still;
        if let Some(sources) = EventSources::from_bits(still) {
            self.activity(out, who, k, sources, wall, now);
        }
    }

    /// Keeps `ev`, which closed at instant `now`, for a late verdict. If the camera already has
    /// [`MAX_KEPT`], the oldest leaves early, unwatched, so it is settled like a lost analysis.
    pub(super) fn keep(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        ev: OpenEv,
        end: (UnixMs, EndReason),
        now: u64,
    ) {
        k.forget_kept(now);
        if k.kept.len() >= MAX_KEPT
            && let Some(mut old) = k.kept.pop_front()
        {
            let touched = old.ev.wall_at(now);
            self.change_verdict(out, who, &mut old.ev, Some(old.end), Verdict::None, touched);
            self.counters.kept_evicted = self.counters.kept_evicted.saturating_add(1);
        }
        k.kept.push_back(Kept {
            ev,
            end,
            until: now.saturating_add(KEEP_MS),
            fresh: k.is_fresh(now),
            latched: 0,
        });
    }

    /// The service stops at `wall`: the analysis is lost and no late verdict will come. The open
    /// event is settled by its close, which follows. What was not seen may be in the part of the video that
    /// nobody has analysed yet, so complete evidence does not count here.
    pub(super) fn stop_analysis(
        &mut self,
        out: &mut Vec<Transition>,
        who: Who<'_>,
        k: &mut KeyState,
        wall: UnixMs,
        now: u64,
    ) {
        k.forget_kept(now);
        k.frame = None;
        if let Some(e) = &mut k.ev {
            e.complete = false;
        }
        for Kept { mut ev, end, .. } in std::mem::take(&mut k.kept) {
            self.change_verdict(out, who, &mut ev, Some(end), Verdict::None, wall);
        }
    }
}

impl Engine {
    /// When `motion` event `id` of `camera` began. The engine knows it while the event is open and
    /// for 30 s after its close, so ask after the step that opened it, also if the same step closed it.
    #[must_use]
    pub fn open_times(&self, camera: &CameraId, id: EventId) -> Option<OpenTimes> {
        let k = self.keys.get(camera)?.get(&JUDGED_KIND)?;
        let mut held = k.kept.iter().map(|kept| &kept.ev).chain(&k.ev);
        held.find(|e| e.id == id).map(|e| OpenTimes {
            started: MonoMs::from_millis(e.started_mono),
            opened: MonoMs::from_millis(e.opened_mono),
        })
    }

    /// `EngineInput::Analysis`.
    pub(super) fn analysis(&mut self, camera: &CameraId, at: Arrival, out: &mut Vec<Transition>) {
        let m = self.advance(at);
        self.expire(at.wall, m, out);
        self.ensure_key(camera, JUDGED_KIND);
        if let Some(k) = self
            .keys
            .get_mut(camera)
            .and_then(|kinds| kinds.get_mut(&JUDGED_KIND))
        {
            k.forget_kept(m);
            // The frame's own arrival, not the engine clock: a late report must not stretch the lease.
            k.saw_frame(at.mono.as_millis());
            let who = Who {
                camera,
                kind: JUDGED_KIND,
            };
            self.shared.settle_without_lease(out, who, k, m);
            sync(&mut self.deadlines, &self.shared, camera, JUDGED_KIND, k);
        }
    }

    /// `EngineInput::VideoArrives`. Without a key there is no event.
    pub(super) fn video_arrives(
        &mut self,
        camera: &CameraId,
        at: Arrival,
        out: &mut Vec<Transition>,
    ) {
        self.with_motion(camera, at, out, |_, _, k, m, _| {
            k.unjudged.get_or_insert(m);
        });
    }

    /// `EngineInput::JudgeEnded`.
    pub(super) fn judge_ended(
        &mut self,
        camera: &CameraId,
        at: Arrival,
        out: &mut Vec<Transition>,
    ) {
        self.with_motion(camera, at, out, |shared, who, k, m, out| {
            shared.end_complete(out, who, k, m);
        });
    }

    /// Does `work` on the `motion` key of `camera`, if there is one, at the instant of `at`.
    fn with_motion(
        &mut self,
        camera: &CameraId,
        at: Arrival,
        out: &mut Vec<Transition>,
        work: impl FnOnce(&mut Shared, Who<'_>, &mut KeyState, u64, &mut Vec<Transition>),
    ) {
        let m = self.advance(at);
        self.expire(at.wall, m, out);
        let kinds = self.keys.get_mut(camera);
        if let Some(k) = kinds.and_then(|kinds| kinds.get_mut(&JUDGED_KIND)) {
            let who = Who {
                camera,
                kind: JUDGED_KIND,
            };
            work(&mut self.shared, who, k, m, out);
            sync(&mut self.deadlines, &self.shared, camera, JUDGED_KIND, k);
        }
    }

    /// `EngineInput::Judged` and `EngineInput::FilterOff`.
    pub(super) fn judged(
        &mut self,
        id: EventId,
        camera: &CameraId,
        word: Word,
        at: Arrival,
        out: &mut Vec<Transition>,
    ) {
        let m = self.advance(at);
        self.expire(at.wall, m, out);
        let holds = |k: &KeyState| k.ev.as_ref().is_some_and(|e| e.id == id);
        let kinds = self.keys.get_mut(camera);
        let wrong_kind = kinds.as_ref().is_some_and(|kinds| {
            kinds
                .iter()
                .any(|(kind, k)| *kind != JUDGED_KIND && holds(k))
        });
        let c = &mut self.shared.counters;
        if wrong_kind {
            c.verdicts_wrong_kind = c.verdicts_wrong_kind.saturating_add(1);
        } else if let Some(k) = kinds.and_then(|kinds| kinds.get_mut(&JUDGED_KIND)) {
            let who = Who {
                camera,
                kind: JUDGED_KIND,
            };
            self.shared.judge(out, who, k, id, word, (at.wall, m));
            sync(&mut self.deadlines, &self.shared, camera, JUDGED_KIND, k);
        } else {
            c.verdicts_unknown_event = c.verdicts_unknown_event.saturating_add(1);
        }
    }
}
