//! Attacks on the measured size per connected added area (#830, round 2), against a model
//! that keeps everything in the simplest way.
#![expect(
    clippy::arithmetic_side_effects,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use super::super::areas::AreaMark::{Added, Locked, Removed};
use super::super::areas::FilterSwitch;
use super::super::scene::{Dice, block};
use super::scenes::{QUIET, all_hit};
use super::*;

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

fn edit(marks: &[(AreaMark, CellSet)]) -> AreasEdit {
    let mut all = Vec::new();
    for (mark, cells) in marks {
        let cells = cells.iter();
        all.extend(cells.map(|c| (*mark, c.column().into(), c.row().into())));
    }
    AreasEdit::new(all, FilterSwitch::On).unwrap()
}

/// One cell of one mode.
#[derive(Clone, Copy)]
struct Own {
    /// In 1/256 cells.
    size: u32,
    /// Blocks since an hour with motion.
    idle: u32,
    slots: u32,
}

const NEW: Own = Own {
    size: 0,
    idle: 91,
    slots: 0,
};

struct Model {
    cells: [Vec<(Cell, Own)>; 2],
    added: Vec<Cell>,
    locked: CellSet,
    slots: u32,
}

impl Model {
    fn new() -> Self {
        let cells = || Cell::all().map(|cell| (cell, NEW)).collect();
        Self {
            cells: [cells(), cells()],
            added: Vec::new(),
            locked: QUIET,
            slots: 0,
        }
    }

    fn slot(&mut self, mode: usize, hit: &CellSet, size: u32) {
        for (_, own) in self.cells[mode]
            .iter_mut()
            .filter(|(c, _)| hit.contains(*c))
        {
            own.size = ((9 * own.size + 256 * size) / 10).max(256 * size);
            own.slots += 1;
            if own.slots == 3 {
                own.idle = 0;
            }
        }
        self.slots += 1;
        for (cell, own) in self.cells.iter_mut().flatten() {
            if self.slots.is_multiple_of(12) {
                own.slots = 0;
            }
            if self.slots.is_multiple_of(96) {
                own.idle += 1;
                if own.idle > 90 {
                    let is_added = self.added.contains(cell);
                    *own = Own {
                        size: if is_added { own.size } else { 0 },
                        ..NEW
                    };
                }
            }
        }
    }

    /// The added cells that can be reached from `cell` step by step.
    fn connected(&self, cell: Cell) -> Vec<Cell> {
        let mut found = vec![cell];
        let mut at = 0;
        while let Some(&from) = found.get(at) {
            for &next in &self.added {
                let is_near = from.column().abs_diff(next.column()) <= 1
                    && from.row().abs_diff(next.row()) <= 1;
                if is_near && !found.contains(&next) {
                    found.push(next);
                }
            }
            at += 1;
        }
        found
    }

    fn size(&self, mode: usize, cell: Cell, learned: &CellSet) -> Option<f32> {
        let measured = |cell: Cell| {
            let mut all = self.cells[mode].iter();
            let own = all.find(|(c, _)| *c == cell).unwrap().1.size;
            f32::from(u16::try_from(own).unwrap()) / 256.0
        };
        let own = measured(cell);
        if self.locked.contains(cell) {
            None
        } else if learned.contains(cell) {
            Some(own)
        } else if !self.added.contains(&cell) {
            None
        } else if own > 0.0 {
            Some(own)
        } else {
            let area = self.connected(cell);
            let half = (f32::from(u16::try_from(area.len()).unwrap()) / 2.0).max(3.0);
            let most = area.into_iter().map(measured).fold(0.0, f32::max);
            Some(if most > 0.0 {
                half.min(most.max(3.0))
            } else {
                half
            })
        }
    }
}

/// Areas that are joined, split, cut by locks and removals or touch at a corner, in both
/// modes, over blocks, restarts and the loss of what was learned.
#[test]
fn the_usual_size_is_that_of_a_simple_model_after_every_change() {
    let mut own_or_shared = [0; 2];
    for seed in 0..6 {
        let mut dice = Dice::new(8301 + seed * 13);
        let mut any = move |most: u32| u8::try_from(dice.roll(most)).unwrap();
        let (mut mask, mut model) = (MotionMask::new(), Model::new());
        for step in 0..30 {
            let mut place = |most| block(6 + any(12), 4 + any(9), any(most) + 1, any(most) + 1);
            let [a, b, locked, removed] = [place(7), place(7), place(2), place(2)];
            let (moving, kind) = (place(3), any(8));
            if kind < 3 || step == 0 {
                let removed = removed.difference(&locked);
                let added = a.union(&b).difference(&locked).difference(&removed);
                let edit = edit(&[(Added, added), (Locked, locked), (Removed, removed)]);
                let expected = mask.edited_areas(&edit);
                mask.edit_areas(&edit);
                assert_eq!(*mask.areas(), expected);
                model.added = added.iter().collect();
                model.locked = locked;
                for (_, own) in model
                    .cells
                    .iter_mut()
                    .flatten()
                    .filter(|(c, _)| removed.contains(*c))
                {
                    *own = NEW;
                }
            } else if kind == 3 {
                let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
                mask = MotionMask::from_bytes(&mask.to_bytes()).unwrap();
                assert!(!mask.restore_areas(areas));
            } else if kind == 4 && step % 3 == 0 {
                let areas = mask.areas().clone();
                mask = MotionMask::new();
                let _ = mask.restore_areas(areas);
                let (added, locked) = (std::mem::take(&mut model.added), model.locked);
                model = Model::new();
                (model.added, model.locked) = (added, locked);
            }
            let (mode, size) = (usize::from(any(2)), any(24) + 1);
            for number in 0..[2, 40, 97][usize::from(any(3))] {
                let removed = *mask.areas().cells(Removed);
                let hit = if number % 12 < 1 + any(3) {
                    moving
                } else {
                    QUIET
                };
                let hit = hit.difference(&removed);
                let mut hits = all_hit(0);
                for (cell, peak) in Cell::all().zip(hits.as_flattened_mut()) {
                    *peak = if hit.contains(cell) { size } else { 0 };
                }
                let finished = Finished {
                    hits,
                    is_crowded: false,
                    blocked: None,
                };
                let _ = mask.learn(MODES[mode], &finished, false);
                model.slot(mode, &hit, size.into());
            }
            for (number, mode) in MODES.into_iter().enumerate() {
                for cell in Cell::all().filter(|c| c.row() < 21 && (5..26).contains(&c.column())) {
                    let expected = model.size(number, cell, mask.learned(mode));
                    let found = mask.usual_size(mode, cell);
                    assert_eq!(found, expected, "{seed} {step} {mode:?} {cell:?}");
                    if model.added.contains(&cell) {
                        let own = model.cells[number].iter().find(|(c, _)| *c == cell);
                        own_or_shared[usize::from(own.unwrap().1.size > 0)] += 1;
                    }
                }
            }
        }
    }
    assert!(
        own_or_shared.iter().all(|count| *count > 500),
        "{own_or_shared:?}"
    );
}
