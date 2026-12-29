//! Where the time of a camera went.
//!
//! **The rule.** Every millisecond from the start of the first file to the end of the last one is either analysed or in
//! exactly one hole with a cause. Four small differences are summed up and not told one by one: files that begin a
//! little later or earlier than the one before them ended, and decoders whose frames of 200 ms end
//! a little before or after their video.
//! Each is at most a second, at one border of files or one end of a decoder. So
//!
//! ```text
//! all = analysed + not_played + files_late + files_early + decoder_short + decoder_over
//! ```
//!
//! holds to the millisecond. `files_early` and `decoder_over` are negative. The reader gives pieces without a break between them, and a session of the decoder is
//! measured against the pieces it took. A run that was stopped is accounted for up to its last frame.

use serde_json::{Value, json};

use super::feed::{Session, Taken};
use super::reader::{Cause, Gop, Hole, LONGEST_STEP_MS, Piece};
use super::report;

const FRAME_MS: i64 = 200;

/// Why a session is over.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Ending {
    /// Its video ended.
    Done,
    Failed,
    /// The user ended the run.
    Stopped,
}

#[derive(Debug)]
pub(super) struct Account {
    begin: i64,
    end: i64,
    pub(super) holes: Vec<Hole>,
    analysed: i64,
    late: i64,
    early: i64,
    short: i64,
    over: i64,
    /// Video that was left out since an earlier file has it: how often, and how long.
    twice: (u64, i64),
    waits: u64,
    /// The last decoder failed, so the next one has to wait for a keyframe.
    is_broken: bool,
}

impl Account {
    pub(super) const fn new(begin: i64) -> Self {
        Self {
            begin,
            end: begin,
            holes: Vec::new(),
            analysed: 0,
            late: 0,
            early: 0,
            short: 0,
            over: 0,
            twice: (0, 0),
            waits: 0,
            is_broken: false,
        }
    }

    /// Takes the next piece and returns the video that a new decoder can start with.
    pub(super) fn pass(&mut self, piece: Piece) -> Option<Gop> {
        match piece {
            Piece::Gop(gop) if self.is_broken && !gop.starts_with_keyframe() => {
                let mut taken = Taken::default();
                taken.add(&gop);
                self.take(taken);
                // It belongs to what the last decoder lost.
                if let Some(hole) = self.holes.last_mut() {
                    hole.to = hole.to.saturating_add(gop.ms);
                }
                None
            }
            Piece::Gop(gop) => {
                self.is_broken = false;
                Some(gop)
            }
            Piece::Hole(hole) => {
                self.is_broken = false;
                self.end = hole.to;
                self.holes.push(hole);
                None
            }
            Piece::Twice(ms) => {
                self.twice = (
                    self.twice.0.saturating_add(1),
                    self.twice.1.saturating_add(ms),
                );
                None
            }
        }
    }

    fn take(&mut self, taken: Taken) {
        self.late = self.late.saturating_add(taken.late);
        self.early = self.early.saturating_add(taken.early);
        self.end = taken.end;
    }

    /// Takes the end of a session: what it took and did not analyse is lost, or not reached if the user ended the run.
    pub(super) fn session(&mut self, session: &Session, ending: Ending) {
        self.take(session.taken);
        self.waits = self.waits.saturating_add(session.waits);
        let given = i64::try_from(session.frames).unwrap_or(i64::MAX);
        let given = given.saturating_mul(FRAME_MS);
        self.analysed = self.analysed.saturating_add(given);
        let short = session.taken.ms.saturating_sub(given);
        let missing = short.max(0);
        let from = self.end.saturating_sub(missing);
        let is_lost = (session.frames == 0 && short > 0) || short > LONGEST_STEP_MS;
        self.is_broken = ending == Ending::Failed;
        if ending == Ending::Stopped {
            self.end = from;
        } else if self.is_broken || is_lost {
            let (to, why) = (self.end, Cause::DecoderFailed);
            self.holes.push(Hole { from, to, why });
        } else {
            self.short = self.short.saturating_add(missing);
        }
        self.over = self.over.saturating_add(short.min(0));
    }

    /// All the time, and its parts, which add up to it.
    pub(super) fn time(&self) -> (i64, [(&'static str, i64); 6]) {
        let lost = self.holes.iter().map(Hole::ms);
        let parts = [
            ("analysed", self.analysed),
            ("not_played", lost.fold(0, i64::saturating_add)),
            ("files_late", self.late),
            ("files_early", self.early),
            ("decoder_short", self.short),
            ("decoder_over", self.over),
        ];
        (self.end.saturating_sub(self.begin), parts)
    }

    /// Adds what is known to the report of a camera.
    pub(super) fn json(&self) -> Value {
        let (all, parts) = self.time();
        let mut time =
            serde_json::Map::from_iter(parts.map(|(name, ms)| (name.to_owned(), ms.into())));
        time.insert("all".to_owned(), all.into());
        json!({
            "time_ms": time,
            "not_played": report::holes(&self.holes),
            "shown_twice": {"count": self.twice.0, "seconds": self.twice.1 / 1000},
            "waits_for_the_decoder": self.waits,
        })
    }
}
