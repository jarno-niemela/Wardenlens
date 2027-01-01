//! Attacks on the words and the limit of the squares that are not watched (#942).

#![cfg(not(target_arch = "wasm32"))]

use wardenlens_ui::api::client::{ApiError, CallFailure};
use wardenlens_ui::api::types::{
    CountsDto, FilteredDto, LearnedDto, MaskMode, MaskState, MotionMaskDto,
};
use wardenlens_ui::event_filter::not_watched_text;
use wardenlens_ui::mask_areas::{CellSet, LEAST_WATCHED, Mark, Marks};
use wardenlens_ui::mask_edit::Editor;

/// What the server sends for the view `of` of the camera.
fn view(of: u32, revision: u32, marks: &Marks) -> MotionMaskDto {
    MotionMaskDto {
        mode: Some(MaskMode::Day),
        learned: LearnedDto {
            day: Vec::new(),
            infrared: Vec::new(),
        },
        added: Some(marks.added.list()),
        removed: Some(marks.removed.list()),
        locked: Some(marks.locked.list()),
        not_watched: Some(marks.not_watched.list()),
        columns: 32,
        rows: 24,
        state: MaskState::Active,
        cause: None,
        revision: Some(format!("{of}-{revision}")),
        view: Some(of.to_string()),
        read_in_block: Some(7),
        filter: Some(true),
        counts: CountsDto {
            since: None,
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

fn failed(error: ApiError, code: Option<&str>) -> CallFailure {
    CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after: None,
    }
}

fn not_watched(from: [u32; 2], to: [u32; 2]) -> Marks {
    Marks {
        not_watched: CellSet::rectangle(from, to),
        ..Marks::default()
    }
}

/// The judge filters nothing while the mask covers more than a quarter of the picture, and says so for these squares too
/// (`a_quarter_of_the_picture_is_counted_without_the_road` in core). So the page must not say that nobody is reported there.
#[test]
fn while_the_mask_is_too_large_the_page_does_not_say_that_the_street_is_hidden() {
    let mut mask = view(1, 1, &not_watched([0, 14], [31, 19]));
    assert!(not_watched_text(&mask).unwrap().contains("is not reported"));
    mask.state = MaskState::TooLarge;
    let text = not_watched_text(&mask).unwrap();
    assert!(!text.contains("is not reported"), "{text}");
}

/// Two admins draw a street each, and both together leave too little. Each of them alone could be saved.
#[test]
fn two_streets_that_together_leave_too_little_are_not_sent() {
    let mut editor = Editor::new(&view(1, 1, &Marks::default()), CellSet::default()).unwrap();
    editor.press([0, 0], false);
    editor.drag_to([31, 11]);
    editor.release();
    editor.mark(Some(Mark::NotWatched));
    assert!(editor.save().is_some());
    editor.save_failed(&failed(ApiError::Status(409), Some("outdated")));
    let other = not_watched([0, 12], [31, 22]);
    assert!(!editor.see(&view(1, 2, &other)));
    editor.go_on();
    assert!(editor.areas().marks().watched() < LEAST_WATCHED);
    assert_eq!(editor.save(), None);
    assert!(editor.warning().unwrap().contains("cannot be saved"));
    // There is a way on.
    editor.press([0, 11], false);
    editor.drag_to([31, 9]);
    editor.release();
    editor.mark(None);
    assert!(editor.save().is_some());
}
