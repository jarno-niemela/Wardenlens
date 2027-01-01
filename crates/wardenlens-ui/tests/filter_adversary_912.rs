//! Attacks on the page with the false-alarm filter of a camera (task #912), over its public pure half: a model server with two
//! admins, lost answers and late writes, and the words beside the numbers of the same page.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::unwrap_used,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use wardenlens_ui::api::client::{ApiError, CallFailure, TransportError};
use wardenlens_ui::api::types::{
    CountsDto, FilteredDto, LearnedDto, MaskState, ModeProgressDto, MotionMaskDto, ProgressDto,
};
use wardenlens_ui::event_filter::{Next, Page, ReadFailure, progress_lines, state_text};

const NOW: i64 = 1_768_478_400_000;

fn progress(day: u32, infrared: u32) -> ProgressDto {
    let of = |learned_cells| ModeProgressDto {
        learned_cells,
        moved_cells: 0,
        most_hours: 0,
    };
    ProgressDto {
        blocks: 4,
        hours: 0,
        slots: 0,
        day: of(day),
        infrared: of(infrared),
    }
}

fn mask(state: MaskState, revision: u32, is_on: bool) -> MotionMaskDto {
    let is_known = state != MaskState::Loading;
    MotionMaskDto {
        columns: 32,
        rows: 24,
        state,
        cause: None,
        mode: None,
        learned: LearnedDto {
            day: Vec::new(),
            infrared: Vec::new(),
        },
        revision: is_known.then(|| format!("1-{revision}")),
        view: is_known.then(|| "1".to_owned()),
        read_in_block: is_known.then_some(4),
        filter: is_known.then_some(is_on),
        added: is_known.then(Vec::new),
        removed: is_known.then(Vec::new),
        locked: is_known.then(Vec::new),
        not_watched: is_known.then(Vec::new),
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
        progress: is_known.then(|| progress(0, 0)),
    }
}

/// The server tells the state for the mode the camera is in now, and what is learned for both: on its first nights a camera
/// that has learned the garden by day is `learning` in infrared.
#[test]
fn the_state_does_not_deny_what_the_same_page_says_is_learned() {
    for (day, infrared) in [(12, 0), (0, 12)] {
        let mask = MotionMaskDto {
            progress: Some(progress(day, infrared)),
            ..mask(MaskState::Learning, 1, true)
        };
        let lines = progress_lines(mask.progress.as_ref());
        assert!(
            lines.iter().any(|line| line.contains("12 squares learned")),
            "{lines:?}"
        );
        let text = state_text(&mask).text;
        assert!(
            !text.contains("no such place yet"),
            "{text:?} beside {lines:?}"
        );
    }
}

/// A small generator, so that a failing run can be repeated.
struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0.checked_rem(sides).unwrap()
    }
}

/// What the server has.
struct Server {
    revision: u32,
    is_on: bool,
    /// A write that has begun and has no result.
    open: Option<bool>,
}

impl Server {
    fn set(&mut self, is_on: bool) {
        self.is_on = is_on;
        self.revision = self.revision.checked_add(1).unwrap();
    }

    fn view(&self) -> MotionMaskDto {
        let state = match (self.open, self.is_on) {
            (Some(_), _) => MaskState::Loading,
            (None, true) => MaskState::Active,
            (None, false) => MaskState::Off,
        };
        mask(state, self.revision, self.is_on)
    }
}

fn failed(error: ApiError, code: Option<&str>) -> CallFailure {
    CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after: None,
    }
}

/// The user of the page and another admin press in any order, answers are lost and writes end late. Once the world is quiet and
/// the page has nothing more to do by itself, it shows what the server had at its last answer, and never says "saved" of
/// a position that the server did not have then.
#[test]
fn the_page_never_settles_on_a_state_that_the_server_did_not_have() {
    for seed in 1..=2_000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut server = Server {
            revision: 1,
            is_on: true,
            open: None,
        };
        let mut page = Page::default();
        let mut has_begun = false;
        for step in 0..60 {
            let is_quiet = step >= 30;
            if !is_quiet && dice.roll(4) == 0 && server.open.is_none() {
                server.set(!server.is_on);
            }
            if dice.roll(2) == 0
                && let Some(wanted) = server.open.take()
                && dice.roll(2) == 0
            {
                server.set(wanted);
            }
            if !is_quiet
                && dice.roll(3) == 0
                && let Some(request) = page.press()
            {
                let is_newest = request.revision == format!("1-{}", server.revision);
                let answer = if server.open.is_some() {
                    Err(failed(ApiError::Status(409), Some("loading")))
                } else if !is_newest {
                    Err(failed(ApiError::Status(409), Some("outdated")))
                } else {
                    match dice.roll(4) {
                        0 => Err(failed(ApiError::Status(503), Some("unavailable"))),
                        1 => {
                            server.open = Some(request.filter);
                            Err(failed(ApiError::Status(503), Some("not_known_yet")))
                        }
                        2 => {
                            server.set(request.filter);
                            Err(failed(ApiError::Transport(TransportError::Network), None))
                        }
                        _ => {
                            server.set(request.filter);
                            Ok(server.view())
                        }
                    }
                };
                page.press_ended(answer, NOW);
            }
            // The user reloads or retries once when everything is quiet; else the page reads only when it wants to.
            if !has_begun || page.next() != Next::Nothing || step == 30 {
                has_begun = true;
                let ticket = page.read_started().unwrap();
                let answer = if !is_quiet && dice.roll(4) == 0 {
                    Err(ReadFailure::NoConnection)
                } else {
                    Ok(server.view())
                };
                page.read_ended(ticket, answer, NOW);
            }
        }
        assert_eq!(page.next(), Next::Nothing, "seed {seed}: it ends");
        assert_eq!(page.is_on(), Some(server.is_on), "seed {seed}");
        assert!(page.can_press(), "seed {seed}");
        let said = page.change_text();
        let denied = if server.is_on {
            "Saved: the filter is off."
        } else {
            "Saved: the filter is on."
        };
        assert_ne!(said, denied, "seed {seed}");
    }
}
