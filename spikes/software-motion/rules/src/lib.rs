//! ADR 0019 section 3 as a prototype: from what each frame shows to the signals for the event engine. One value per camera.
//! `wall` and `mono` are milliseconds. A prototype: plain integers, no error handling.

pub const WINDOW: usize = 5;
pub const NEEDED: usize = 3;
pub const QUIET: u32 = 10;
pub const BLIND: u32 = 25;
pub const BUCKET: u64 = 10;
pub const REFILL: u64 = 120_000;
pub const SILENCE: u64 = 2_000;

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Seen {
    /// Warm-up: nothing can be said.
    Nothing,
    /// A light step; whether the picture was still settling from the one before.
    Step { settling: bool },
    /// A valid frame: enough cells in one blob, or a wide change; how much there is to see in the picture.
    Valid { moving: bool, sight: Sight },
}
/// The spread of the cell means: below the limit, between the two limits, above both.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Sight { Blind, Edge, Clear }
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Signal { Active(i64), Inactive(i64), Lost(i64) }

pub struct Rules {
    hold: u64,
    /// Wall time, moving, further light step.
    window: Vec<(i64, bool, bool)>,
    open: bool,
    quiet: u32,
    /// Frames without movement in a row, blind ones too.
    still: u32,
    blind_frames: u32,
    blind: bool,
    /// A further light step was among the moving frames of the open event: the judge must not call it a light change.
    doubt: bool,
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
        Self { hold, window: vec![], open: false, quiet: 0, still: 0, blind_frames: 0, blind: false, doubt: false, last_moving: 0, last_seen: 0, last_frame: 0, tokens: BUCKET, refilled: 0, due: None, joins_until: 0 }
    }
    pub fn is_open(&self) -> bool { self.open }
    /// The state `limited`.
    pub fn is_limited(&self) -> bool { self.due.is_some() }
    pub fn is_blind(&self) -> bool { self.blind }
    pub fn is_doubt(&self) -> bool { self.doubt }

    /// A frame arrived.
    pub fn frame(&mut self, wall: i64, mono: u64, seen: Seen) -> Option<Signal> {
        self.last_frame = mono;
        let (mut is_step, mut is_quiet) = (false, false);
        let moving = match seen {
            Seen::Nothing => { self.lose(); return self.end(mono); }
            Seen::Step { settling } => {
                self.last_seen = wall;
                if !settling { self.window.clear(); return self.end(mono); }
                is_step = true;
                true
            }
            Seen::Valid { moving, sight } => {
                match sight {
                    Sight::Blind => { self.blind_frames += 1; self.blind |= self.blind_frames >= BLIND; }
                    Sight::Edge => {}
                    Sight::Clear => { self.blind_frames = 0; self.blind = false; }
                }
                is_quiet = sight == Sight::Clear || sight == Sight::Edge && !self.blind;
                if moving || is_quiet { self.last_seen = wall; }
                moving
            }
        };
        self.window.push((wall, moving, is_step));
        if self.window.len() > WINDOW { self.window.remove(0); }
        if moving {
            self.last_moving = wall;
            self.quiet = 0;
            self.still = 0;
            if matches!(self.due, Some(Signal::Inactive(_))) { self.due = None; }
        } else {
            self.still += 1;
            self.quiet += u32::from(is_quiet);
        }
        self.doubt |= self.open && is_step;
        let first = self.window.iter().find(|f| f.1).map(|f| f.0);
        if self.window.iter().filter(|f| f.1).count() >= NEEDED {
            self.due = None; // also after lost video: the movement joins the event that still waits for its end
            if !self.open {
                self.refill(mono);
                if mono >= self.joins_until { self.tokens = self.tokens.saturating_sub(1); }
                self.open = true;
                self.doubt = self.window.iter().any(|f| f.2);
                return first.map(Signal::Active);
            }
        }
        if self.open && self.quiet >= QUIET && self.due.is_none() { self.due = Some(Signal::Inactive(self.last_moving)); }
        if self.still >= BLIND { self.lose(); } // too few of them were quiet: most of the picture cannot be seen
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
        (self.quiet, self.still) = (0, 0);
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
        self.quiet = 0; // the five frames stay: a movement may just have begun
        if let Some(Signal::Inactive(_)) = self.due { self.joins_until = mono + self.hold; }
        self.due.take()
    }
}
