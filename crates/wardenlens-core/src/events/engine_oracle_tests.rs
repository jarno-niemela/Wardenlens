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

struct Open {
    seen: u8,
    sw: i64,
    sm: u64,
    hold: Option<(u64, i64)>,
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
}

impl Oracle {
    pub(super) fn new(hold: u64, max: u64, burst: u64) -> Self {
        Self {
            keys: BTreeMap::new(),
            hold,
            max,
            last: 0,
            burst,
        }
    }

    fn open(k: &mut Key, id: (char, u8), srcs: u8, sw: i64, sm: u64, out: &mut Vec<Rec>) {
        k.ev = Some(Open {
            seen: srcs,
            sw,
            sm,
            hold: None,
        });
        out.push(Rec {
            cam: id.0,
            kind: id.1,
            change: OPENED,
            srcs,
            start: sw,
            end: None,
            reason: None,
        });
    }

    fn close(k: &mut Key, id: (char, u8), end: i64, r: EndReason, out: &mut Vec<Rec>) {
        if let Some(e) = k.ev.take() {
            out.push(Rec {
                cam: id.0,
                kind: id.1,
                change: CLOSED,
                srcs: e.seen,
                start: e.sw,
                end: Some(clamp(end, e.sw)),
                reason: Some(r.code()),
            });
        }
    }

    fn expire(&mut self, m: u64, out: &mut Vec<Rec>) {
        let (max, hold) = (self.max, self.hold);
        // Keys are independent, so scanning them in key order (not global deadline order) gives the
        // same set of records; the comparison sorts.
        for (id, k) in &mut self.keys {
            loop {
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
                let Some((d, ty)) = due else { break };
                if d > m {
                    break;
                }
                let holding = k.ev.as_ref().is_some_and(|e| e.hold.is_some());
                if ty < 2 && holding {
                    let stop = k.ev.as_ref().unwrap().hold.unwrap().1;
                    Self::close(k, *id, stop, EndReason::Stopped, out);
                } else if ty == 1 {
                    let e = k.ev.as_ref().unwrap();
                    let end = e.sw + i64::try_from(max).unwrap();
                    k.latched |= k.active;
                    k.active = 0;
                    Self::close(k, *id, end, EndReason::MaxDuration, out);
                } else {
                    k.take(d);
                    let p = k.pend.remove(0);
                    Self::open(k, *id, p.srcs, p.sw, p.sm, out);
                    match (p.stop, p.lost) {
                        (Some((sw, _)), true) => {
                            Self::close(k, *id, sw, EndReason::SourceLost, out);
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
        self.expire(m, out);
        let (hold, burst) = (self.hold, self.burst);
        match inp {
            In::Sig { cam, kind, src, op } => {
                let Some(code) = kind.event_code() else {
                    return;
                };
                let id = (cam, code);
                let k = self.keys.entry(id).or_insert_with(|| Key::new(burst));
                let b = bit(src);
                for st in match op {
                    Op::Active => vec![true],
                    Op::Inactive => vec![false],
                    Op::Pulse => vec![true, false],
                } {
                    if st {
                        Self::active(k, id, b, wall, m, hold, out);
                    } else {
                        Self::inactive(k, b, wall, m, hold);
                    }
                }
            }
            In::Lost { cam, src } => {
                let b = bit(src);
                for (id, k) in self.keys.iter_mut().filter(|(id, _)| id.0 == cam) {
                    k.latched &= !b;
                    if k.ev.as_ref().is_some_and(|e| e.hold.is_some()) {
                        continue;
                    }
                    k.active &= !b;
                    if k.active == 0 {
                        if k.ev.is_some() {
                            Self::close(k, *id, wall, EndReason::SourceLost, out);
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
                for (id, k) in &mut self.keys {
                    Self::close(k, *id, wall, EndReason::Restart, out);
                    k.pend.clear();
                    k.active = 0;
                }
            }
        }
        self.expire(m, out);
    }

    fn active(
        k: &mut Key,
        id: (char, u8),
        b: u8,
        wall: i64,
        m: u64,
        hold: u64,
        out: &mut Vec<Rec>,
    ) {
        if k.latched & b != 0 {
            return;
        }
        k.active |= b;
        if let Some(e) = &mut k.ev {
            e.hold = None;
            if e.seen & b == 0 {
                e.seen |= b;
                out.push(Rec {
                    cam: id.0,
                    kind: id.1,
                    change: UPDATED,
                    srcs: e.seen,
                    start: e.sw,
                    end: None,
                    reason: None,
                });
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
            Self::open(k, id, b, wall, m, out);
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
