//! Attacks on round 2 of the page with the false-alarm filter (task #912): many reads under way at a time, pauses, a page that is
//! hidden and shown, presses and retries in any order. The loop of `filter_page.rs` is copied here over the public pure half.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use wardenlens_ui::api::client::{ApiError, CallFailure, TransportError};
use wardenlens_ui::api::types::{CountsDto, FilteredDto, LearnedDto, MaskState, MotionMaskDto};
use wardenlens_ui::event_filter::{Next, Page, ReadFailure, Ticket};

const NOW: i64 = 1_768_478_400_000;

fn mask(is_loading: bool, revision: u32, is_on: bool) -> MotionMaskDto {
    let known = !is_loading;
    MotionMaskDto {
        columns: 32,
        rows: 24,
        mode: None,
        learned: LearnedDto {
            day: Vec::new(),
            infrared: Vec::new(),
        },
        state: if is_loading {
            MaskState::Loading
        } else {
            MaskState::Learning
        },
        cause: None,
        revision: known.then(|| format!("1-{revision}")),
        view: known.then(|| "1".to_owned()),
        read_in_block: known.then_some(4),
        filter: known.then_some(is_on),
        added: known.then(Vec::new),
        removed: known.then(Vec::new),
        locked: known.then(Vec::new),
        not_watched: known.then(Vec::new),
        counts: CountsDto {
            since: Some(NOW),
            real: 0,
            none: 0,
            filtered: FilteredDto {
                usual_motion: 0,
                streak: 0,
                light_change: 0,
                not_watched: 0,
            },
        },
        progress: None,
    }
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        usize::try_from(self.0 % u64::try_from(sides).unwrap()).unwrap()
    }
}

type Answer = Result<MotionMaskDto, ReadFailure>;

/// The page with its requests and pauses under way.
struct Browser {
    page: Page,
    is_visible: bool,
    is_loading: bool,
    revision: u32,
    is_on: bool,
    reads: Vec<(Ticket, Answer)>,
    press: Option<Result<MotionMaskDto, CallFailure>>,
    pauses: Vec<Ticket>,
    sent: usize,
}

impl Browser {
    fn new() -> Self {
        let mut browser = Self {
            page: Page::default(),
            is_visible: true,
            is_loading: false,
            revision: 1,
            is_on: true,
            reads: Vec::new(),
            press: None,
            pauses: Vec::new(),
            sent: 0,
        };
        browser.read(false);
        browser
    }

    /// The answer is fixed when it is sent, so a slow one is old.
    fn read(&mut self, is_lost: bool) {
        let Some(ticket) = self.page.read_started() else {
            return;
        };
        let answer = if is_lost {
            Err(ReadFailure::NoConnection)
        } else {
            Ok(mask(self.is_loading, self.revision, self.is_on))
        };
        self.sent += 1;
        self.reads.push((ticket, answer));
    }

    fn go_on(&mut self) {
        match self.page.next() {
            Next::Nothing => {}
            Next::Read => self.read(false),
            Next::ReadLater => {
                let ticket = self.page.read_started();
                self.pauses.extend(ticket);
            }
        }
    }

    fn end_read(&mut self, at: usize) {
        let (ticket, answer) = self.reads.remove(at);
        if self.page.read_ended(ticket, answer, NOW) {
            self.go_on();
        }
    }

    fn end_pause(&mut self, at: usize) {
        let ticket = self.pauses.remove(at);
        if self.page.wait_ended(ticket, self.is_visible) {
            self.read(false);
        }
    }

    fn see(&mut self, is_visible: bool) {
        self.is_visible = is_visible;
        if is_visible && self.page.shown() {
            self.read(false);
        }
    }

    fn edit(&mut self) {
        self.revision += 1;
    }

    fn press(&mut self, dice: &mut Dice) {
        let Some(request) = self.page.press() else {
            return;
        };
        let failure = |error, code: Option<&str>| CallFailure {
            error,
            code: code.map(str::to_owned),
            retry_after: None,
        };
        let is_newest = request.revision == format!("1-{}", self.revision);
        self.press = Some(if self.is_loading || !is_newest {
            Err(failure(ApiError::Status(409), Some("outdated")))
        } else if dice.roll(3) == 0 {
            Err(failure(ApiError::Transport(TransportError::Network), None))
        } else {
            self.is_on = request.filter;
            self.edit();
            Ok(mask(false, self.revision, self.is_on))
        });
    }

    fn end_press(&mut self) {
        if let Some(answer) = self.press.take() {
            self.page.press_ended(answer, NOW);
            self.go_on();
        }
    }

    /// Ends all that is under way, in the order of `dice`; how many reads that took.
    fn settle(&mut self, dice: &mut Dice) -> usize {
        let before = self.sent;
        for _ in 0..200 {
            self.end_press();
            if !self.reads.is_empty() {
                let at = dice.roll(self.reads.len());
                self.end_read(at);
            } else if !self.pauses.is_empty() {
                let at = dice.roll(self.pauses.len());
                self.end_pause(at);
            } else {
                return self.sent - before;
            }
        }
        usize::MAX
    }
}

/// While hidden the page comes to rest whatever the server does; once it is seen again and the server is ready, it ends its
/// work and does not stop in the middle of something.
#[test]
fn the_page_neither_reads_for_ever_nor_stops_before_it_has_finished() {
    for seed in 1..=5_000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut b = Browser::new();
        for _ in 0..80 {
            match dice.roll(10) {
                0 => b.is_loading = !b.is_loading,
                1 => b.edit(),
                2 => b.press(&mut dice),
                3 => b.end_press(),
                4 => {
                    let is_visible = dice.roll(2) == 0;
                    b.see(is_visible);
                }
                // The retry button, which is there after a failure.
                5 if b.page.failure().is_some() => {
                    b.page.retry();
                    let is_lost = dice.roll(2) == 0;
                    b.read(is_lost);
                }
                // The connection breaks for the reads under way.
                6 => {
                    for (_, answer) in &mut b.reads {
                        *answer = Err(ReadFailure::NoConnection);
                    }
                }
                7 if !b.pauses.is_empty() => {
                    let at = dice.roll(b.pauses.len());
                    b.end_pause(at);
                }
                _ if !b.reads.is_empty() => {
                    let at = dice.roll(b.reads.len());
                    b.end_read(at);
                }
                _ => {}
            }
        }
        b.see(false);
        let reads = b.settle(&mut dice);
        assert!(reads <= 2, "seed {seed}: {reads} reads while hidden");
        b.is_loading = false;
        b.see(true);
        let reads = b.settle(&mut dice);
        assert!(reads <= 5, "seed {seed}: {reads} reads to finish");
        assert_eq!(
            b.page.next(),
            Next::Nothing,
            "seed {seed}: it stopped early"
        );
        assert_ne!(b.page.notice(), "Loading\u{2026}", "seed {seed}");
        assert!(
            b.page.failure().is_some() || b.page.can_press(),
            "seed {seed}"
        );
    }
}

/// `409 other_view` is also the answer for a camera that was removed since the service started, and the card of an old event
/// leads there. Then no restart shows its filter.
#[test]
fn a_camera_that_was_removed_is_not_said_to_come_back_with_a_restart() {
    let text = ReadFailure::from(&ApiError::Status(409)).text();
    assert!(text.contains("removed"), "{text:?}");
}
