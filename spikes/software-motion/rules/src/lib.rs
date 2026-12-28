//! ADR 0019 section 3 as a prototype: from what each frame shows to the signals for the event engine. One value per camera.
//! `wall` and `mono` are milliseconds. A prototype: plain integers, no error handling.

pub const WINDOW: usize = 5;
pub const NEEDED: usize = 3;
pub const QUIET: u32 = 10;
pub const PLAIN: u32 = 25;
pub const BUCKET: u64 = 10;
pub const REFILL: u64 = 120_000;
pub const SILENCE: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seen {
    /// Warm-up: nothing can be said.
    Nothing,
    /// A light step; whether the picture was still settling from the one before.
    Step { settling: bool },
    /// A valid frame: enough cells in one blob, or a wide change; whether the picture is plain.
    Valid { moving: bool, plain: bool },
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Signal { Active(i64), Inactive(i64), Lost(i64) }

pub struct Rules {
    hold: u64,
    window: Vec<(i64, bool)>,
    open: bool,
    quiet: u32,
    plain: u32,
    last_moving: i64,
    last_seen: i64,
    last_frame: u64,
    tokens: u64,
    refilled: u64,
    /// The end that is due, and waits while the bucket is empty.
    due: Option<Signal>,
    /// Until when a start joins the event that just ended (the hold of the engine).
    joins_until: u64,
}
impl Rules {
    pub fn new(hold: u64) -> Self {
        Self { hold, window: vec![], open: false, quiet: 0, plain: 0, last_moving: 0, last_seen: 0, last_frame: 0, tokens: BUCKET, refilled: 0, due: None, joins_until: 0 }
    }
    pub fn is_open(&self) -> bool { self.open }
    /// The state `limited`.
    pub fn is_limited(&self) -> bool { self.due.is_some() }
    pub fn is_plain(&self) -> bool { self.plain >= PLAIN }

    /// A frame arrived.
    pub fn frame(&mut self, wall: i64, mono: u64, seen: Seen) -> Option<Signal> {
        self.last_frame = mono;
        let moving = match seen {
            Seen::Nothing => { self.lose(); return self.end(mono); }
            Seen::Step { settling: false } => { self.window.clear(); self.last_seen = wall; return self.end(mono); }
            Seen::Step { settling: true } => true,
            Seen::Valid { moving, plain } => {
                self.plain = if plain && !moving { self.plain.saturating_add(1) } else { 0 };
                if self.plain == 0 { self.last_seen = wall; }
                moving
            }
        };
        self.window.push((wall, moving));
        if self.window.len() > WINDOW { self.window.remove(0); }
        if moving {
            self.last_moving = wall;
            self.quiet = 0;
            if matches!(self.due, Some(Signal::Inactive(_))) { self.due = None; }
        } else if self.plain == 0 {
            self.quiet += 1;
        }
        let first = self.window.iter().find(|f| f.1).map(|f| f.0);
        if self.window.iter().filter(|f| f.1).count() >= NEEDED {
            self.due = None; // also after lost video: the movement joins the event that still waits for its end
            if !self.open {
                self.refill(mono);
                if mono >= self.joins_until { self.tokens = self.tokens.saturating_sub(1); }
                self.open = true;
                return first.map(Signal::Active);
            }
        }
        if self.plain == PLAIN { self.lose(); }
        if self.open && self.quiet >= QUIET && self.due.is_none() { self.due = Some(Signal::Inactive(self.last_moving)); }
        self.end(mono)
    }
    /// Time passed, at least once a second.
    pub fn tick(&mut self, mono: u64) -> Option<Signal> {
        if mono.saturating_sub(self.last_frame) >= SILENCE { self.lose(); }
        self.end(mono)
    }
    /// The engine closed the event of this source by itself, or the event is missing from the open set. `replaced`: the open
    /// set already holds a new event of this source, opened by the engine; it becomes ours.
    pub fn closed(&mut self, replaced: bool) -> Option<Signal> {
        if !self.open { return None; }
        if replaced {
            self.tokens = self.tokens.saturating_sub(1);
            let due = self.due.take(); // nothing moves: the new event ends at once
            self.open = due.is_none();
            return due;
        }
        self.window.clear();
        self.quiet = 0;
        self.due = None;
        self.joins_until = 0;
        std::mem::take(&mut self.open).then_some(Signal::Inactive(self.last_moving))
    }
    fn lose(&mut self) {
        self.window.clear();
        self.quiet = 0;
        if self.open && self.due.is_none() { self.due = Some(Signal::Lost(self.last_seen)); }
    }
    fn refill(&mut self, mono: u64) {
        if self.tokens >= BUCKET { self.refilled = mono; } // a full bucket earns nothing
        while mono - self.refilled >= REFILL && self.tokens < BUCKET { self.refilled += REFILL; self.tokens += 1; }
        if self.tokens >= BUCKET { self.refilled = mono; }
    }
    /// An end is sent only while a start is left, so that the next start never has to wait.
    fn end(&mut self, mono: u64) -> Option<Signal> {
        self.due?;
        self.refill(mono);
        if self.tokens == 0 { return None; }
        self.open = false;
        self.quiet = 0;
        self.window.clear();
        if let Some(Signal::Inactive(_)) = self.due { self.joins_until = mono + self.hold; }
        self.due.take()
    }
}
