//! Per-`(camera, kind)` state of the event engine and its open-rate bucket (ADR 0007 section 4,
//! rules 1 to 7), with what the verdict needs (ADR 0017 section 6). Pure bookkeeping: the engine owns the rules, this owns the data and the bucket.

use std::collections::VecDeque;

use super::engine_verdict::Kept;
use super::{EventId, EventSources, Verdict};
use crate::time::UnixMs;

/// Open-rate bucket burst (ADR 0007 section 4, rule 7).
pub(super) const BURST: u64 = 10;
/// One token per this many monotonic milliseconds.
pub(super) const REFILL_MS: u64 = 10_000;
/// Pending opens kept per key; a further new activity is coalesced into the newest entry.
pub(super) const MAX_PENDING: usize = 4;

/// A hold in progress: the monotonic deadline and the wall time of the stop that started it.
#[derive(Debug, Clone, Copy)]
pub(super) struct Hold {
    pub(super) deadline: u64,
    pub(super) stop_wall: UnixMs,
}

/// The open event of a key.
#[derive(Debug, Clone)]
pub(super) struct OpenEv {
    pub(super) id: EventId,
    /// The stored `sources` union; never shrinks.
    pub(super) seen: EventSources,
    pub(super) started: UnixMs,
    pub(super) started_mono: u64,
    /// When the engine opened it: later than `started_mono` if it waited for a token.
    pub(super) opened_mono: u64,
    pub(super) hold: Option<Hold>,
    pub(super) verdict: Verdict,
    /// The judge said that a second look is running: a pending verdict may take longer.
    pub(super) second_look: bool,
    /// The last word of the judge was that the evidence is complete, and no lease came after it.
    pub(super) complete: bool,
    /// The verdict is `None` only because the user does not want filtering. For the latch, and only
    /// there, the event counts as filtered (ADR 0017 section 12).
    pub(super) only_filter_off: bool,
}

/// How a pending open's activity ended before it could open (TYPE-1: a stop and a loss are one enum).
#[derive(Debug, Clone, Copy)]
pub(super) enum PendStop {
    /// The last source went inactive.
    Inactive { wall: UnixMs, mono: u64 },
    /// The source's connection dropped: final, closes as `source_lost` when it opens.
    Lost { wall: UnixMs },
}

/// An `Active` that found the bucket empty: kept, with its original arrival (rule 7).
#[derive(Debug, Clone)]
pub(super) struct Pending {
    pub(super) started: UnixMs,
    pub(super) started_mono: u64,
    pub(super) sources: EventSources,
    pub(super) stop: Option<PendStop>,
}

/// What a key is waiting for next.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum DueKind {
    /// The end of the analysis lease, while the verdict of an event depends on it.
    Lease,
    /// The deadline of a pending verdict.
    Verdict,
    /// Video arrives again and nobody has judged it in time, while complete evidence hides an event.
    Unjudged,
    /// The hold deadline.
    Hold,
    /// The `max_open` deadline.
    Max,
    /// The next token, for a pending open.
    Token,
}

/// The state of one `(camera, kind)`.
#[derive(Debug, Clone)]
pub(super) struct KeyState {
    /// Source bits currently `Active` and not latched.
    pub(super) active: u8,
    /// Source bits latched by a `max_duration` close (rule 5).
    pub(super) latched: u8,
    pub(super) ev: Option<OpenEv>,
    pub(super) pending: VecDeque<Pending>,
    /// Closed events that a late verdict may still change, oldest first. Only on a `motion` key.
    pub(super) kept: VecDeque<Kept>,
    /// Arrival of the newest valid frame the analysis reported. Only on a `motion` key.
    pub(super) frame: Option<u64>,
    /// Since when video arrives again without a valid frame. Only on a `motion` key.
    pub(super) unjudged: Option<u64>,
    tokens: u64,
    refill_at: u64,
    burst: u64,
    /// The deadline registered for this key in the engine's index (the earliest `due`).
    pub(super) scheduled: Option<u64>,
}

impl KeyState {
    pub(super) fn new(burst: u64) -> Self {
        Self {
            active: 0,
            latched: 0,
            ev: None,
            pending: VecDeque::new(),
            kept: VecDeque::new(),
            frame: None,
            unjudged: None,
            tokens: burst,
            refill_at: 0,
            burst,
            scheduled: None,
        }
    }

    /// Anchored token times: token k after the anchor arrives at `anchor + k * REFILL_MS`. A full
    /// bucket restarts its clock at `t`, so idle time earns nothing beyond the burst (rule 7).
    fn refill(&mut self, t: u64) {
        let n = t.saturating_sub(self.refill_at) / REFILL_MS;
        if self.tokens.saturating_add(n) >= self.burst {
            self.tokens = self.burst;
            self.refill_at = t;
        } else {
            self.tokens = self.tokens.saturating_add(n);
            self.refill_at = self.refill_at.saturating_add(n.saturating_mul(REFILL_MS));
        }
    }

    /// Takes a token at monotonic instant `t`, if one is available then.
    pub(super) fn take(&mut self, t: u64) -> bool {
        self.refill(t);
        if self.tokens > 0 {
            self.tokens = self.tokens.saturating_sub(1);
            true
        } else {
            false
        }
    }

    /// The instant the next pending open can take a token. A pending entry is only ever created
    /// when the bucket was empty, and the bucket only refills inside `take`, which a pending
    /// entry's own deadline calls at exactly `refill_at + REFILL_MS` (one token), so while any entry
    /// waits the bucket holds no token and the next one is one refill period after the anchor.
    fn token_at(&self) -> u64 {
        self.refill_at.saturating_add(REFILL_MS)
    }

    /// The key's earliest deadline and what it is, with `max_open` in monotonic milliseconds.
    /// Ties follow the order of [`DueKind`] (the verdict first, so that a close carries it), and deadlines that coincide on one key are all
    /// reached (the first one popped changes the state and the next `due` is recomputed).
    pub(super) fn due(&self, max_open: u64) -> Option<(u64, DueKind)> {
        let rules = if let Some(e) = &self.ev {
            let max = (e.started_mono.saturating_add(max_open), DueKind::Max);
            Some(match e.hold {
                Some(h) => max.min((h.deadline, DueKind::Hold)),
                None => max,
            })
        } else if self.pending.is_empty() {
            None
        } else {
            Some((self.token_at(), DueKind::Token))
        };
        rules.into_iter().chain(self.verdict_due()).min()
    }

    pub(super) fn is_holding(&self) -> bool {
        self.ev.as_ref().is_some_and(|e| e.hold.is_some())
    }
}
