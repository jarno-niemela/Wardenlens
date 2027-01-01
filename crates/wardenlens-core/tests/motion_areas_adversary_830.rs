//! Adversarial tests for the user areas of the motion mask (#830), only through the public
//! API: forged stored values and marks in any order.
#![expect(
    clippy::arithmetic_side_effects,
    clippy::unwrap_used,
    clippy::indexing_slicing,
    reason = "test code over synthetic data; an overflow is a failing test"
)]

use wardenlens_core::motion::{
    AREAS_BYTES, AreaMark, AreasEdit, AreasEditError, Cell, CellSet, FilterSwitch, MASK_BYTES,
    Mode, MotionMask, UserAreas,
};

const MODES: [Mode; 2] = [Mode::Day, Mode::Infrared];

/// FNV-1a over everything but the place of the sum.
fn seal(bytes: &mut [u8], sum_at: usize) {
    let mut sum = 0x811c_9dc5_u32;
    for (at, byte) in bytes.iter().enumerate() {
        if !(sum_at..sum_at + 4).contains(&at) {
            sum = (sum ^ u32::from(*byte)).wrapping_mul(0x0100_0193);
        }
    }
    bytes[sum_at..sum_at + 4].copy_from_slice(&sum.to_le_bytes());
}

/// A stored mask in block `block` that has learned every cell in both modes.
fn everything_learned(block: u32) -> MotionMask {
    let mut bytes = MotionMask::new().to_bytes();
    assert_eq!(bytes.len(), MASK_BYTES);
    bytes[4..8].copy_from_slice(&block.to_le_bytes());
    for cell in bytes[16..].chunks_mut(26) {
        cell[1] = 0x01; // one hour, two blocks ago
        cell[22] = 9; // 9 cells
        cell[23] = 2;
        cell[24] = 0x80;
        cell[25] = 2;
    }
    seal(&mut bytes, 12);
    MotionMask::from_bytes(&bytes).unwrap()
}

fn all_places() -> impl Iterator<Item = (u32, u32)> + Clone {
    (0..24).flat_map(|row| (0..32).map(move |column| (column, row)))
}

fn cell((column, row): (u32, u32)) -> Cell {
    Cell::new(column.try_into().unwrap(), row.try_into().unwrap()).unwrap()
}

#[test]
fn a_lock_and_a_removal_hold_on_a_mask_that_learned_everything_in_any_block() {
    for block in [0, 1, 41, 42, u32::MAX - 1, u32::MAX] {
        let mut mask = everything_learned(block);
        let marks = all_places().map(|(column, row)| {
            let kinds = [AreaMark::Added, AreaMark::Locked, AreaMark::Removed];
            (
                kinds[usize::try_from((column + row) % 3).unwrap()],
                column,
                row,
            )
        });
        mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::On).unwrap());
        let mut restored = everything_learned(block);
        let areas = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
        let _ = restored.restore_areas(areas);
        for mask in [&mask, &restored] {
            for (place, mode) in all_places().flat_map(|p| MODES.map(|mode| (p, mode))) {
                let is_added = (place.0 + place.1) % 3 == 0;
                assert_eq!(mask.area(mode).contains(cell(place)), is_added, "{block}");
                let size = mask.usual_size(mode, cell(place));
                assert_eq!(size, is_added.then_some(9.0), "{block} {place:?}");
            }
        }
        assert_eq!(restored.learned(Mode::Day), mask.learned(Mode::Day));
    }
}

/// Dates that no program wrote, the latest included, on masks of any age.
#[test]
fn forged_dates_never_panic_and_never_let_the_mark_go_early() {
    let removed = CellSet::from_iter([cell((31, 23))]);
    for date in [1, 2, 42, 43, u32::MAX - 1, u32::MAX] {
        let mut bytes = UserAreas::default().to_bytes();
        bytes[AREAS_BYTES - 4..].copy_from_slice(&date.to_le_bytes());
        seal(&mut bytes, 4);
        for block in [0, 41, 42, 43, 84, u32::MAX] {
            let areas = UserAreas::from_bytes(&bytes).unwrap();
            assert_eq!(*areas.cells(AreaMark::Removed), removed);
            let mut mask = everything_learned(block);
            let _ = mask.restore_areas(areas);
            let is_over = block.saturating_sub(date - 1) >= 42;
            let kept = *mask.areas().cells(AreaMark::Removed);
            assert_eq!(kept.is_empty(), is_over, "{date} {block}");
            assert_eq!(mask.learned(Mode::Day).contains(cell((31, 23))), is_over);
            let again = UserAreas::from_bytes(&mask.areas().to_bytes()).unwrap();
            assert_eq!(*again.cells(AreaMark::Removed), kept);
        }
    }
}

#[test]
fn numbers_that_would_wrap_into_the_grid_are_outside_and_an_endless_list_ends() {
    for (column, row) in [
        (32, 0),
        (0, 24),
        (256, 0),
        (0, 256),
        (1 << 16, 1 << 16),
        (u32::MAX, 0),
        (0, u32::MAX),
        (1 << 31, 1),
    ] {
        let edit = AreasEdit::new([(AreaMark::Locked, column, row)], FilterSwitch::On);
        assert_eq!(edit, Err(AreasEditError::OutsideGrid { column, row }));
    }
    let endless = all_places().cycle().map(|(c, r)| (AreaMark::Locked, c, r));
    let refused = AreasEdit::new(endless, FilterSwitch::On);
    assert_eq!(
        refused,
        Err(AreasEditError::ListedTwice { column: 0, row: 0 })
    );
}

#[test]
fn the_order_of_the_marks_does_not_matter() {
    let marked = |(column, row): (u32, u32)| match (column * 7 + row * 5) % 4 {
        0 => Some((AreaMark::Added, column, row)),
        1 => Some((AreaMark::Locked, column, row)),
        2 => Some((AreaMark::Removed, column, row)),
        _ => None,
    };
    let forwards: Vec<_> = all_places().filter_map(marked).collect();
    let mut backwards = forwards.clone();
    backwards.reverse();
    let [a, b] = [forwards, backwards].map(|marks| {
        let mut mask = everything_learned(7);
        mask.edit_areas(&AreasEdit::new(marks, FilterSwitch::Off).unwrap());
        (mask.areas().to_bytes(), mask.to_bytes())
    });
    assert_eq!(a, b);
}
