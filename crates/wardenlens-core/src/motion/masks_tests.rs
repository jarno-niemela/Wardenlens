//! What a page is told about a mask, for every combination of what can hold at the same time.

use super::areas::{AreaMark, AreasEdit, FilterSwitch};
use super::mask::scenes::{area, mask_of};
use super::masks::*;
use super::picture::Mode;
use super::{CellSet, MotionMask, UserAreas};
use crate::events::VerdictCounts;

/// It has learned a plant.
fn plant_mask() -> MotionMask {
    mask_of(&area(5.0, 10.0, 4, 3), 9)
}

/// The same after an edit with these marks.
fn edited(marks: &[(AreaMark, CellSet)], filter: FilterSwitch) -> MotionMask {
    let mut mask = plant_mask();
    let marks = marks.iter().flat_map(|(mark, cells)| {
        let places = cells
            .iter()
            .map(|c| (*mark, c.column().into(), c.row().into()));
        places.collect::<Vec<_>>()
    });
    mask.edit_areas(&AreasEdit::new(marks, filter).unwrap());
    mask
}

fn user(mask: &MotionMask) -> Box<EditableAreas> {
    Box::new(EditableAreas {
        revision: "1-1".to_owned(),
        view: "1".to_owned(),
        read_in_block: 0,
        areas: mask.areas().clone(),
    })
}

/// Not analysed, then the switch, then the size, then an empty mask.
#[test]
fn the_first_of_several_states_is_told() {
    use FilterSwitch::{Off, On};
    let everything = super::scene::block(0, 0, 32, 24);
    let small = edited(&[], On);
    let hidden = |mark| edited(&[(mark, everything)], On);
    let large = |filter| edited(&[(AreaMark::Added, everything)], filter);
    let down = NotAnalysed::SourceDown;
    let cases = vec![
        (None, MotionMask::new(), MaskEffect::Learning),
        (None, small.clone(), MaskEffect::Active),
        (None, large(On), MaskEffect::TooLarge),
        (None, large(Off), MaskEffect::Off),
        (None, edited(&[], Off), MaskEffect::Off),
        // Something is learned, but the mask is empty.
        (None, hidden(AreaMark::Locked), MaskEffect::Learning),
        (None, hidden(AreaMark::Removed), MaskEffect::Learning),
        (Some(down), small, MaskEffect::NotAnalysed(down)),
        (Some(down), large(Off), MaskEffect::NotAnalysed(down)),
        (Some(down), MotionMask::new(), MaskEffect::NotAnalysed(down)),
    ];
    for (cause, mask, expected) in cases {
        assert_eq!(MaskEffect::of(cause, &mask, Mode::Day), expected);
    }
    // The other mode has learned nothing.
    let infrared = MaskEffect::of(None, &edited(&[], On), Mode::Infrared);
    assert_eq!(infrared, MaskEffect::Learning);
}

/// Learned areas are new until an admin has seen them, but not while nobody can be told what for.
#[test]
fn what_is_learned_is_told_as_far_as_it_is_known() {
    let mut mask = plant_mask();
    let mut areas = UserAreas::default();
    areas.add_new(Mode::Day, mask.learned(Mode::Day));
    let _ = mask.restore_areas(areas);
    let known = |mask: &MotionMask| MaskState::Known(MaskEffect::Active, user(mask));
    let of = |state, mask: &MotionMask| {
        let view = MaskView::new(state, Some(Mode::Day), mask);
        assert_eq!(view.learned_in_infrared, []);
        assert_eq!(
            (view.counts, view.progress),
            (VerdictCounts::default(), None)
        );
        view.learned_by_day
            .iter()
            .map(|a| a.is_new)
            .collect::<Vec<_>>()
    };
    assert_eq!(of(known(&mask), &mask), [true]);
    assert_eq!(of(MaskState::AreasUnreadable, &mask), [false]);
    assert_eq!(of(MaskState::Loading, &mask), [false; 0]);
    mask.edit_areas(&AreasEdit::new([], FilterSwitch::Off).unwrap());
    assert_eq!(of(known(&mask), &mask), [false], "the filter is off");
    mask.edit_areas(&AreasEdit::new([], FilterSwitch::On).unwrap());
    assert_eq!(of(known(&mask), &mask), [true], "and it is still new");
}
