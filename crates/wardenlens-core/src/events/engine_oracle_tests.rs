//! A naive reference model of the ADR 0007 engine rules (the appendix B prototype, ported): plain
//! integers, a linear scan over every key per input, no deadline index. It is the oracle the
//! proptests compare the real engine against (P11), so an index or scheduling bug cannot hide.

use std::collections::BTreeMap;

use super::harness::{CLOSED, Ev, In, OPENED, Op, Rec, UPDATED, bit};
use crate::events::EndReason;

const MAXCAP: i64 = 3_600_000;
/// The largest `UnixMs`, relative to `T0`.
const MAX_WALL_OFF: i64 = 4_102_444_799_999 - super::harness::T0;
const MAX_PEND: usize = 4;
const REFILL_MS: u64 = 10_000;

fn clamp(end: i64, start: i64) -> i64 {
    end.max(start)
        .min(start.saturating_add(MAXCAP))
        .min(MAX_WALL_OFF)
}

/// Verdict codes: `(code, filter reason)`.
type V = (u8, Option<u8>);
const NONE: V = (0, None);
const PENDING: V = (1, None);

/// True when, at instant `t`, the analysis whose newest frame is `frame` counts as lost.
fn lost(frame: Option<u64>, t: u64) -> bool {
    frame.is_none_or(|f| t >= f.saturating_add(5000))
}

/// What asking for `to` does to `from` (ADR 0017 section 6, "Allowed changes"), written out again.
fn allowed(from: V, to: V) -> bool {
    matches!((from.0, to.0), (1, 0 | 2 | 3) | (0, 2) | (3, 0 | 2))
}

struct Open {
    /// How many events the key had opened before.
    nth: usize,
    v: V,
    om: u64,
    look: bool,
    /// The judge saw everything up to the lost video (ADR 0019 section 4).
    full: bool,
    seen: u8,
    sw: i64,
    sm: u64,
    hold: Option<(u64, i64)>,
}

/// The stored bit of the analysis.
const OURS: u8 = 8;

impl Open {
    /// Whether it stays filtered although nothing is analysed.
    fn stays(&self) -> bool {
        self.v.0 == 3 && self.full && self.seen == OURS
    }

    /// When the verdict changes by itself, with the newest frame `frame`, and video that is `back`.
    fn runs_out(&self, frame: Option<u64>, back: Option<u64>) -> Option<u64> {
        let lease = frame.map_or(0, |f| f.saturating_add(5000));
        match self.v.0 {
            1 => Some(
                lease.min(
                    self.om
                        .saturating_add(if self.look { 30_000 } else { 10_000 }),
                ),
            ),
            3 if self.stays() => back.map(|b| b + 10_000),
            3 => Some(lease),
            _ => None,
        }
    }
}

/// A closed motion event; never dropped, `cm` tells how long it can change.
struct Shut {
    e: Open,
    end: i64,
    reason: u8,
    cm: u64,
    /// The analysis had seen the last 2 s before the close.
    seen_to_end: bool,
    /// Sources that this close latched.
    silenced: u8,
}

impl Shut {
    fn rec(&self, id: (char, u8)) -> Rec {
        Rec {
            change: UPDATED,
            end: Some(self.end),
            reason: Some(self.reason),
            ..self.e.rec(id, UPDATED)
        }
    }
    fn alive(&self, t: u64) -> bool {
        t < self.cm.saturating_add(30_000)
    }
}

impl Open {
    fn rec(&self, id: (char, u8), change: u8) -> Rec {
        Rec {
            cam: id.0,
            kind: id.1,
            change,
            srcs: self.seen,
            start: self.sw,
            end: None,
            reason: None,
            verdict: self.v,
        }
    }
}

struct Pend {
    sw: i64,
    sm: u64,
    srcs: u8,
    stop: Option<(i64, u64)>,
    lost: bool,
}

struct Key {
    active: u8,
    latched: u8,
    ev: Option<Open>,
    pend: Vec<Pend>,
    tokens: u64,
    refill_at: u64,
    burst: u64,
    opened: usize,
    shut: Vec<Shut>,
    /// The first sign of video since the newest valid frame.
    back: Option<u64>,
}

impl Key {
    fn new(burst: u64) -> Self {
        Self {
            active: 0,
            latched: 0,
            ev: None,
            pend: Vec::new(),
            tokens: burst,
            refill_at: 0,
            burst,
            opened: 0,
            shut: Vec::new(),
            back: None,
        }
    }
    fn refill(&mut self, t: u64) {
        let n = t.saturating_sub(self.refill_at) / REFILL_MS;
        if self.tokens + n >= self.burst {
            self.tokens = self.burst;
            self.refill_at = t;
        } else {
            self.tokens += n;
            self.refill_at = self.refill_at.saturating_add(n * REFILL_MS);
        }
    }
    fn take(&mut self, t: u64) -> bool {
        self.refill(t);
        if self.tokens > 0 {
            self.tokens -= 1;
            true
        } else {
            false
        }
    }
    fn token_at(&self) -> u64 {
        if self.tokens > 0 {
            self.refill_at
        } else {
            self.refill_at.saturating_add(REFILL_MS)
        }
    }
}

/// The reference engine. Keys are `(camera, event code)`.
pub(super) struct Oracle {
    keys: BTreeMap<(char, u8), Key>,
    hold: u64,
    max: u64,
    last: u64,
    burst: u64,
    /// Newest valid frame per camera.
    frames: BTreeMap<char, u64>,
    /// Verdicts for an unknown event, for another kind, and refused.
    pub(super) ignored: [u64; 3],
}

impl Oracle {
    pub(super) fn new(hold: u64, max: u64, burst: u64) -> Self {
        Self {
            keys: BTreeMap::new(),
            hold,
            max,
            last: 0,
            burst,
            frames: BTreeMap::new(),
            ignored: [0; 3],
        }
    }

    /// `now` is the instant of the open and the newest frame of the camera.
    fn open(
        k: &mut Key,
        id: (char, u8),
        srcs: u8,
        (sw, sm): (i64, u64),
        now: (u64, Option<u64>),
        out: &mut Vec<Rec>,
    ) {
        let e = Open {
            nth: k.opened,
            v: if id.1 == 1 && !lost(now.1, now.0) {
                PENDING
            } else {
                NONE
            },
            om: now.0,
            look: false,
            full: false,
            seen: srcs,
            sw,
            sm,
            hold: None,
        };
        out.push(e.rec(id, OPENED));
        k.opened += 1;
        k.ev = Some(e);
    }

    /// `now` as for `open`.
    fn close(
        k: &mut Key,
        id: (char, u8),
        end: i64,
        r: EndReason,
        now: (u64, Option<u64>),
        out: &mut Vec<Rec>,
    ) {
        if let Some(mut e) = k.ev.take() {
            let at = now.0.max(e.om);
            let seen_to_end = now.1.is_some_and(|f| at.saturating_sub(f) <= 2000);
            if e.v.0 == 3 && !seen_to_end && !e.stays() {
                e.v = NONE;
            }
            let end = clamp(end, e.sw);
            let shut = Shut {
                e,
                end,
                reason: r.code(),
                cm: at,
                seen_to_end,
                silenced: 0,
            };
            out.push(Rec {
                change: CLOSED,
                ..shut.rec(id)
            });
            if id.1 == 1 {
                k.shut.push(shut);
                assert!(
                    k.shut.iter().filter(|s| s.alive(at)).count() <= 14,
                    "the open limit bounds the kept events"
                );
            }
        }
    }

    /// Sets `None` where the verdict has run out at instant `t`.
    fn run_out(k: &mut Key, id: (char, u8), t: u64, frame: Option<u64>, out: &mut Vec<Rec>) {
        let back = k.back;
        let over = |e: &Open| e.runs_out(frame, back).is_some_and(|x| x <= t);
        for s in &mut k.shut {
            if (s.e.v == PENDING || s.alive(t)) && over(&s.e) {
                s.e.v = NONE;
                out.push(s.rec(id));
            }
        }
        if let Some(e) = &mut k.ev
            && over(e)
        {
            e.v = NONE;
            out.push(e.rec(id, UPDATED));
        }
    }

    /// `wall` is the wall time of the input that runs this, at `m`.
    fn expire(&mut self, m: u64, wall: i64, out: &mut Vec<Rec>) {
        let (max, hold) = (self.max, self.hold);
        // Keys are independent, so scanning them in key order (not global deadline order) gives the
        // same set of records; the comparison sorts.
        for (id, k) in &mut self.keys {
            let frame = self.frames.get(&id.0).copied().filter(|_| id.1 == 1);
            loop {
                // The verdict goes first when several deadlines are at one instant.
                let back = k.back;
                let soon = k
                    .shut
                    .iter()
                    .filter_map(|s| {
                        let x = s.e.runs_out(frame, back)?;
                        (s.e.v == PENDING || s.alive(x)).then_some(x)
                    })
                    .chain(k.ev.as_ref().and_then(|e| e.runs_out(frame, back)))
                    .min();
                // (deadline, type): 0 hold, 1 max, 2 token
                let mut due: Option<(u64, u8)> = None;
                if let Some(e) = &k.ev {
                    if let Some((dl, _)) = e.hold {
                        due = Some((dl, 0));
                    }
                    let mx = (e.sm.saturating_add(max), 1u8);
                    due = Some(due.map_or(mx, |d| d.min(mx)));
                } else if !k.pend.is_empty() {
                    due = Some((k.token_at(), 2));
                }
                if let Some(x) = soon.filter(|x| *x <= m && due.is_none_or(|(d, _)| *x <= d)) {
                    Self::run_out(k, *id, x, frame, out);
                    continue;
                }
                let Some((d, ty)) = due else { break };
                if d > m {
                    break;
                }
                let holding = k.ev.as_ref().is_some_and(|e| e.hold.is_some());
                if ty < 2 && holding {
                    let stop = k.ev.as_ref().unwrap().hold.unwrap().1;
                    Self::close(k, *id, stop, EndReason::Stopped, (d, frame), out);
                } else if ty == 1 {
                    let e = k.ev.as_ref().unwrap();
                    let end = e.sw + i64::try_from(max).unwrap();
                    let latched = k.latched;
                    k.latched |= k.active;
                    k.active = 0;
                    Self::close(k, *id, end, EndReason::MaxDuration, (d, frame), out);
                    // Only a shown event may keep its sources silent.
                    if let Some(s) = k.shut.last_mut() {
                        s.silenced = k.latched & !latched;
                        if s.e.v.0 == 3 {
                            // the close, on the clock that shows `wall` now
                            let (b, at) = (s.silenced, s.cm);
                            let sw = wall - i64::try_from(m - at).unwrap();
                            k.latched = latched;
                            Self::activity(k, *id, b, sw, (at, frame), hold, out);
                        }
                    }
                } else {
                    k.take(d);
                    let p = k.pend.remove(0);
                    Self::open(k, *id, p.srcs, (p.sw, p.sm), (d, frame), out);
                    match (p.stop, p.lost) {
                        (Some((sw, _)), true) => {
                            Self::close(k, *id, sw, EndReason::SourceLost, (d, frame), out);
                        }
                        (Some((sw, sm)), false) => {
                            if let Some(e) = &mut k.ev {
                                e.hold = Some((sm.saturating_add(hold), sw));
                            }
                        }
                        (None, _) => {}
                    }
                }
            }
        }
    }

    pub(super) fn step(&mut self, inp: In, wall: i64, mono: u64, out: &mut Vec<Rec>) {
        let m = mono.max(self.last);
        self.last = m;
        self.expire(m, wall, out);
        let (hold, burst) = (self.hold, self.burst);
        match inp {
            In::Sig { cam, kind, src, op } => {
                let Some(code) = kind.event_code() else {
                    return;
                };
                let id = (cam, code);
                let k = self.keys.entry(id).or_insert_with(|| Key::new(burst));
                let b = bit(src);
                let frame = self.frames.get(&cam).copied();
                for st in match op {
                    Op::Active => vec![true],
                    Op::Inactive => vec![false],
                    Op::Pulse => vec![true, false],
                } {
                    if st {
                        Self::active(k, id, b, wall, (m, frame), hold, out);
                    } else {
                        Self::inactive(k, b, wall, m, hold);
                    }
                }
            }
            In::Lost { cam, src } => {
                let b = bit(src);
                let frame = self.frames.get(&cam).copied();
                for (id, k) in self.keys.iter_mut().filter(|(id, _)| id.0 == cam) {
                    k.latched &= !b;
                    if k.ev.as_ref().is_some_and(|e| e.hold.is_some()) {
                        continue;
                    }
                    k.active &= !b;
                    if k.active == 0 {
                        if k.ev.is_some() {
                            Self::close(k, *id, wall, EndReason::SourceLost, (m, frame), out);
                        } else if let Some(p) = k.pend.last_mut()
                            && p.stop.is_none()
                        {
                            p.stop = Some((wall, m));
                            p.lost = true;
                        }
                    }
                }
            }
            In::Tick => {}
            In::Shutdown => {
                // Nothing is analysed any more: closed events first, then the open one closes as none.
                self.frames.clear();
                for (id, k) in &mut self.keys {
                    Self::forget_full(k, m);
                    let open = k.ev.take();
                    Self::run_out(k, *id, m, None, out);
                    k.ev = open;
                    if let Some(e) = &mut k.ev
                        && e.v.0 != 2
                    {
                        e.v = NONE;
                    }
                    Self::close(k, *id, wall, EndReason::Restart, (m, None), out);
                    k.shut.clear();
                    k.pend.clear();
                    k.active = 0;
                    k.back = None;
                }
            }
        }
        self.expire(m, wall, out);
    }

    /// The analysis of `cam` saw a frame that arrived at `mono`.
    pub(super) fn frame(&mut self, cam: char, (wall, mono): (i64, u64), out: &mut Vec<Rec>) {
        self.step(In::Tick, wall, mono, out);
        let f = self.frames.entry(cam).or_insert(mono);
        *f = mono.max(*f);
        let m = self.last;
        if let Some(k) = self.keys.get_mut(&(cam, 1)) {
            Self::forget_full(k, m);
            k.back = None;
        }
        self.show_the_unwatched(cam, out);
    }

    /// Video of `cam` arrives again.
    pub(super) fn video(&mut self, cam: char, (wall, mono): (i64, u64), out: &mut Vec<Rec>) {
        self.step(In::Tick, wall, mono, out);
        let (m, burst) = (self.last, self.burst);
        let k = self.keys.entry((cam, 1)).or_insert_with(|| Key::new(burst));
        k.back = k.back.or(Some(m));
    }

    /// Nobody judges the events of `cam` any more.
    pub(super) fn no_judge(&mut self, cam: char, (wall, mono): (i64, u64), out: &mut Vec<Rec>) {
        self.step(In::Tick, wall, mono, out);
        let m = self.last;
        if let Some(k) = self.keys.get_mut(&(cam, 1)) {
            Self::forget_full(k, m);
        }
        self.show_the_unwatched(cam, out);
    }

    /// From instant `m` on no evidence is complete. What closed 30 s before or earlier is settled: its lease ended long
    /// ago, so without this it would change now, as if that had happened while it was kept (#937).
    fn forget_full(k: &mut Key, m: u64) {
        let shut = k.shut.iter_mut().filter(|s| s.alive(m)).map(|s| &mut s.e);
        for e in shut.chain(&mut k.ev) {
            e.full = false;
        }
    }

    /// Without analysis no event stays filtered, unless the evidence is complete.
    fn show_the_unwatched(&mut self, cam: char, out: &mut Vec<Rec>) {
        let (m, frame) = (self.last, self.frames.get(&cam).copied());
        if let Some(k) = self.keys.get_mut(&(cam, 1)).filter(|_| lost(frame, m)) {
            Self::run_out(k, (cam, 1), m, frame, out);
        }
    }

    /// A verdict for the event that is `back` events before the newest one the key has opened.
    pub(super) fn judge(
        &mut self,
        id: (char, u8),
        back: usize,
        (to, full): (V, bool),
        at: (i64, u64),
        out: &mut Vec<Rec>,
    ) {
        let opened = self.keys.get(&id).map_or(0, |k| k.opened);
        let refused = self.ignored[2];
        self.judge_alone(id, back, to, at, out);
        let m = self.last;
        if id.1 == 1
            && let Some(k) = self.keys.get_mut(&id)
            && let Some(nth) = opened.checked_sub(back + 1)
        {
            let shut = k.shut.iter_mut().filter(|s| s.alive(m)).map(|s| &mut s.e);
            for e in shut.chain(&mut k.ev).filter(|e| e.nth == nth) {
                e.full = full && self.ignored[2] == refused;
            }
            self.show_the_unwatched(id.0, out);
        }
    }

    fn judge_alone(
        &mut self,
        id: (char, u8),
        back: usize,
        to: V,
        (wall, mono): (i64, u64),
        out: &mut Vec<Rec>,
    ) {
        let nth = self
            .keys
            .get(&id)
            .and_then(|k| k.opened.checked_sub(back + 1));
        self.step(In::Tick, wall, mono, out);
        let m = self.last;
        let Some((k, nth)) = self.keys.get_mut(&id).zip(nth) else {
            self.ignored[0] += 1;
            return;
        };
        let open = k.ev.as_mut().filter(|e| e.nth == nth);
        let shut = k.shut.iter_mut().find(|s| s.e.nth == nth && s.alive(m));
        if id.1 != 1 {
            self.ignored[usize::from(open.is_some())] += 1;
            return;
        }
        let is_open = open.is_some();
        let Some(e) = open.or(shut.map(|s| &mut s.e)) else {
            self.ignored[0] += 1;
            return;
        };
        if e.v == to {
            e.look |= to == PENDING;
        } else if allowed(e.v, to) && is_open {
            e.v = to;
            out.push(e.rec(id, UPDATED));
        } else if allowed(e.v, to) {
            let s = k.shut.iter_mut().find(|s| s.e.nth == nth).unwrap();
            if to.0 == 3 && !s.seen_to_end {
                self.ignored[2] += 1;
                return;
            }
            s.e.v = to;
            out.push(s.rec(id));
            let silent = s.silenced & k.latched;
            if to.0 == 3 && silent != 0 {
                let from = wall.max(s.end);
                k.latched &= !silent;
                let frame = self.frames.get(&id.0).copied();
                Self::activity(k, id, silent, from, (m, frame), self.hold, out);
            }
        } else {
            self.ignored[2] += 1;
        }
    }

    fn active(
        k: &mut Key,
        id: (char, u8),
        b: u8,
        wall: i64,
        (m, frame): (u64, Option<u64>),
        hold: u64,
        out: &mut Vec<Rec>,
    ) {
        if k.latched & b == 0 {
            Self::activity(k, id, b, wall, (m, frame), hold, out);
        }
    }

    /// Activity of the sources `b`, none of them latched.
    fn activity(
        k: &mut Key,
        id: (char, u8),
        b: u8,
        wall: i64,
        (m, frame): (u64, Option<u64>),
        hold: u64,
        out: &mut Vec<Rec>,
    ) {
        k.active |= b;
        if let Some(e) = &mut k.ev {
            e.hold = None;
            if e.seen & b != b {
                e.seen |= b;
                if e.v.0 == 3 && lost(frame, m) {
                    e.v = NONE; // it was complete, but not for this source
                }
                out.push(e.rec(id, UPDATED));
            }
        } else if !k.pend.is_empty() {
            let full = k.pend.len() >= MAX_PEND;
            let last = k.pend.last_mut().unwrap();
            let flap =
                matches!(last.stop, Some((_, sm)) if !last.lost && m.saturating_sub(sm) < hold);
            if last.stop.is_none() {
                last.srcs |= b;
            } else if flap {
                last.srcs |= b;
                last.stop = None;
            } else if !full {
                k.pend.push(Pend {
                    sw: wall,
                    sm: m,
                    srcs: b,
                    stop: None,
                    lost: false,
                });
            } else {
                last.srcs |= b;
                last.stop = None;
                last.lost = false;
            }
        } else if k.take(m) {
            Self::open(k, id, b, (wall, m), (m, frame), out);
        } else {
            k.pend.push(Pend {
                sw: wall,
                sm: m,
                srcs: b,
                stop: None,
                lost: false,
            });
        }
    }

    fn inactive(k: &mut Key, b: u8, wall: i64, m: u64, hold: u64) {
        if k.latched & b != 0 {
            k.latched &= !b;
            return;
        }
        k.active &= !b;
        if k.active == 0 {
            if let Some(e) = &mut k.ev {
                if e.hold.is_none() {
                    e.hold = Some((m.saturating_add(hold), wall));
                }
            } else if let Some(p) = k.pend.last_mut()
                && p.stop.is_none()
            {
                p.stop = Some((wall, m));
            }
        }
    }
}

/// Runs the oracle over `evs` with the same drive loop as the real engine.
pub(super) fn run_oracle(
    hold: u64,
    max: u64,
    burst: u64,
    evs: &[Ev],
    period: Option<u64>,
    end: u64,
) -> Vec<Rec> {
    let mut oracle = Oracle::new(hold, max, burst);
    let mut out = Vec::new();
    let mut next = period;
    let mut idx = 0;
    loop {
        match (evs.get(idx), next, period) {
            (Some(ev), Some(tick), Some(gap)) if tick < ev.0 => {
                oracle.step(In::Tick, i64::try_from(tick).unwrap(), tick, &mut out);
                next = Some(tick + gap);
            }
            (Some(ev), _, _) => {
                oracle.step(
                    ev.2,
                    ev.1.unwrap_or_else(|| i64::try_from(ev.0).unwrap()),
                    ev.0,
                    &mut out,
                );
                idx += 1;
            }
            (None, Some(tick), Some(gap)) if tick <= end => {
                oracle.step(In::Tick, i64::try_from(tick).unwrap(), tick, &mut out);
                next = Some(tick + gap);
            }
            _ => break,
        }
    }
    oracle.step(In::Tick, i64::try_from(end).unwrap(), end, &mut out);
    out
}
