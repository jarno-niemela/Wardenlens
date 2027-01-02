//! Attacks on round 3 of the cells that are not watched (#942): somebody who walks at random from the road into places with usual
//! motion, and what the judge still knows of the road when its memory is over.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::activity::{Activity, Report, ValidFrame};
use super::super::areas::AreaMark::{Added, Locked, NotWatched};
use super::super::areas::{AreaMark, AreasEdit, FilterSwitch};
use super::super::grid::CellSet;
use super::super::mask::scenes::QUIET;
use super::super::scene::block;
use super::stage::*;
use super::*;

fn road() -> CellSet {
    block(0, 14, 32, 6)
}

fn mask_of(marks: &[(AreaMark, CellSet)]) -> MotionMask {
    let marks = marks.iter().flat_map(|(mark, cells)| {
        let places = cells
            .iter()
            .map(|c| (*mark, c.column().into(), c.row().into()));
        places.collect::<Vec<_>>()
    });
    let mut mask = MotionMask::new();
    mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
    mask
}

struct Dice(u64);

impl Dice {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15))
    }

    fn roll(&mut self, sides: u8) -> u8 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        u8::try_from(self.0 % u64::from(sides)).unwrap()
    }
}

/// He begins on the road, moves at most one cell in a frame, pauses, goes back, and vehicles of any size pass meanwhile. If he is in
/// watched cells during the event, was on the road no longer before it than a way counts, and is shown without the area, then he
/// is shown with it.
#[test]
fn whoever_walks_from_the_road_by_any_way_is_shown_as_if_it_were_watched() {
    let (mut tried, mut in_area) = (0, 0);
    for seed in 1..=150_u64 {
        let mut dice = Dice::new(seed);
        let gap = dice.roll(3);
        let hedge = block(6, 4 - gap, 2 + dice.roll(13), 9);
        let mut marks = vec![(Added, hedge)];
        if dice.roll(3) == 0 {
            let post = block(6 + dice.roll(6), 8, 2, 2).difference(&road());
            marks[0].1 = hedge.difference(&post);
            marks.push((Locked, post));
        }
        let plain = mask_of(&marks);
        marks.push((NotWatched, road()));
        let with_road = mask_of(&marks);

        let (width, height) = (1 + dice.roll(3), 2 + dice.roll(4));
        let (mut column, mut row) = (5 + dice.roll(14), 14_u8);
        let (bus, speed) = (8 * dice.roll(4), 1 + dice.roll(3));
        let pace = 1 + dice.roll(4);
        let (mut person, mut frames) = (Vec::new(), Vec::new());
        for k in 0..100_u8 {
            if k % pace == 0 {
                match dice.roll(8) {
                    0 => column = column.saturating_sub(1),
                    1 => column = (column + 1).min(28),
                    2 => row = (row + 1).min(15),
                    3 => {}
                    _ => row = row.saturating_sub(1).max(6),
                }
            }
            // Now and then nothing of him moves.
            let him = if dice.roll(6) == 0 {
                QUIET
            } else {
                block(column, row, width, height)
            };
            let left = i32::from(k) * i32::from(speed) - 40;
            let bus = super::super::mask::scenes::area(left.into(), 14.0, bus.into(), 6);
            person.push(him);
            frames.push(him.union(&bus));
        }
        let opens = usize::from(dice.roll(80));
        let on_road = person.iter().rposition(|cells| cells.intersects(&road()));
        let Some(last_on_road) = on_road else {
            continue; // nothing of him was seen there
        };
        // In the event he is seen in the mask, and not on the road any more.
        let area = with_road.area(Mode::Day);
        let inside = person.iter().skip(opens.max(last_on_road + 1));
        if inside.filter(|cells| cells.count_in(&area) >= 2).count() < 3
            || opens > last_on_road + 65
        {
            continue;
        }
        let verdict = |mask: &MotionMask| {
            let mut stage = Stage::ready(mask.clone());
            stage.play(&frames[..opens]);
            stage.open(1);
            stage.play(&frames[opens..]);
            stage.close(1);
            stage.play(&[QUIET; 3]);
            stage.verdict(1)
        };
        if verdict(&plain).filter_reason().is_some() {
            continue;
        }
        tried += 1;
        in_area += usize::from(opens > last_on_road);
        let found = verdict(&with_road);
        assert!(
            found.filter_reason().is_none(),
            "seed {seed}: {found:?}, gap {gap}, opens {opens}, last on the road {last_on_road}"
        );
    }
    assert!(tried > 60 && in_area > 30, "{tried}, {in_area}");
}

/// The memory of the road ends. After any traffic, lost frames, changes of the light, of the mode and of the analyser, and then 90
/// quiet frames, the judge finds what one finds that has seen nothing of it, with either method.
#[test]
fn what_was_on_the_road_is_forgotten() {
    let mask = mask_of(&[(NotWatched, road()), (Added, block(4, 6, 14, 7))]);
    let mut found = std::collections::HashSet::new();
    for seed in 1..=40_u64 {
        let mut dice = Dice::new(seed);
        let (mut used, mut fresh) = (Stage::ready(mask.clone()), Stage::ready(mask.clone()));
        let see = |stage: &mut Stage, shot: Shot, seen: CellSet| {
            let report = Report {
                frame: 0,
                mode: Mode::Day,
                is_plain: false,
                spread: 4_000,
                is_step_while_settling: false,
                is_repeat: false,
                ended: &[],
                activity: Activity::Valid(ValidFrame::for_test(seen, false, &[], &[])),
            };
            stage.show_with(shot, Some((&report, Sensitivity::Medium)));
        };
        for _ in 0..80 {
            let thing = block(
                dice.roll(24),
                8 + dice.roll(10),
                1 + dice.roll(8),
                1 + dice.roll(6),
            );
            used.mode = if dice.roll(8) == 0 {
                Mode::Infrared
            } else {
                Mode::Day
            };
            let shot = match dice.roll(12) {
                0 => Shot::WarmUp,
                1 => Shot::LightStep,
                2 => Shot::Settling(thing),
                3 => {
                    used.renew_analyser();
                    Shot::WarmUp
                }
                _ => Shot::Cells(thing),
            };
            see(&mut used, shot, thing);
        }
        used.mode = Mode::Day;
        let raised_by = [CAMERA, BOTH, analysis(Sensitivity::Medium)][usize::from(dice.roll(3))];
        let frames: Vec<_> = (0..25)
            .map(|k: u8| block(8 + k / 2 % 2, 8 + dice.roll(2), 3, 3 + dice.roll(3)))
            .collect();
        for stage in [&mut used, &mut fresh] {
            for _ in 0..90 {
                see(stage, Shot::Cells(QUIET), QUIET);
            }
            stage.out.clear();
            let at = at_once(MonoMs::from_millis(stage.now));
            stage.judge.open(id(1), at, raised_by, &mut stage.out);
            for cells in &frames {
                see(stage, Shot::Cells(*cells), *cells);
            }
            stage.close(1);
            stage.play(&[QUIET; 3]);
        }
        assert_eq!(used.out, fresh.out, "seed {seed}");
        found.insert(fresh.verdict(1));
    }
    assert!(
        found.iter().any(|v| v.filter_reason().is_some()),
        "{found:?}"
    );
}

/// A case that the property `what_is_watched_is_judged_as_if_nothing_else_had_moved` found by chance: somebody comes out of the cells
/// that are not watched 10 s after the open. Both judges show the event, each with a doubt of its own.
#[test]
fn a_late_exit_is_shown_with_another_doubt_than_without_the_cells() {
    let (cut, added) = (block(24, 3, 4, 7), block(0, 0, 1, 1));
    let frames: Vec<_> = (0..90)
        .map(|k| match k {
            56..62 => super::super::mask::scenes::area(27.0 - 0.75 * f64::from(k - 56), 7.0, 1, 3),
            _ => QUIET,
        })
        .collect();
    let judge = |marks: &[(AreaMark, CellSet)], frames: &[CellSet]| {
        let mut stage = Stage::ready(mask_of(marks));
        stage.play(&frames[..10]);
        stage.open(1);
        stage.play(&frames[10..]);
        stage.close(1);
        stage.play(&[QUIET; 3]);
        stage.last(1).unwrap()
    };
    let without: Vec<_> = frames.iter().map(|cells| cells.difference(&cut)).collect();
    let found = [
        judge(&[(NotWatched, cut), (Added, added)], &frames),
        judge(&[(Added, added)], &without),
    ];
    assert_eq!(found, [Finding::SeenOutside, Finding::NoEvidence]);
    assert_eq!(found.map(Finding::verdict), [NONE, NONE]);
}
