//! The edit of the areas: selecting, marking, undo, and every way a save can go.
#![expect(
    clippy::unwrap_used,
    reason = "test code outside #[test] fns; clippy.toml's in-test allowances do not reach it"
)]

use super::*;
use crate::api::client::TransportError;
use crate::api::types::{CountsDto, FilteredDto, LearnedAreaDto, LearnedDto, MaskState};
use proptest::prelude::*;

fn set(cells: &[[u32; 2]]) -> CellSet {
    let cells = cells.iter().copied();
    cells.fold(CellSet::default(), |all, cell| {
        all.union(&CellSet::rectangle(cell, cell))
    })
}

fn marks(added: &[[u32; 2]], removed: &[[u32; 2]], locked: &[[u32; 2]]) -> Marks {
    Marks {
        added: set(added),
        removed: set(removed),
        locked: set(locked),
        not_watched: CellSet::default(),
    }
}

/// What the server tells: `revision`, these marks, and one learned cell by day.
fn stored(revision: &str, marks: &Marks) -> MotionMaskDto {
    MotionMaskDto {
        mode: Some(MaskMode::Day),
        learned: LearnedDto {
            day: vec![LearnedAreaDto {
                cells: set(&[[2, 2]]).list(),
                new: false,
            }],
            infrared: Vec::new(),
        },
        added: Some(marks.added.list()),
        removed: Some(marks.removed.list()),
        locked: Some(marks.locked.list()),
        not_watched: Some(marks.not_watched.list()),
        columns: COLUMNS,
        rows: ROWS,
        state: MaskState::Active,
        cause: None,
        revision: Some(revision.to_owned()),
        view: Some("1".to_owned()),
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

fn without_marks(state: MaskState) -> MotionMaskDto {
    MotionMaskDto {
        state,
        revision: None,
        view: None,
        read_in_block: None,
        filter: None,
        added: None,
        removed: None,
        locked: None,
        not_watched: None,
        ..stored("", &Marks::default())
    }
}

fn old() -> Marks {
    marks(&[[10, 10]], &[[20, 20]], &[[30, 3]])
}

fn editor() -> Editor {
    Editor::new(&stored("1-4", &old()), CellSet::default()).unwrap()
}

/// With `cells` added.
fn added(cells: &[[u32; 2]]) -> Editor {
    let mut editor = editor();
    editor.selection = set(cells);
    editor.mark(Some(Mark::Added));
    editor
}

fn failure(error: ApiError, code: Option<&str>) -> CallFailure {
    CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after: None,
    }
}

/// On its way.
fn saving() -> (Editor, MotionMaskRequest) {
    let mut editor = added(&[[11, 10]]);
    let request = editor.save().unwrap();
    (editor, request)
}

#[test]
fn it_opens_without_a_selection_or_with_one_that_is_not_saved() {
    let empty = editor();
    assert!(empty.selection().is_empty() && !empty.is_dirty() && empty.can_edit());
    assert_eq!(empty.cursor(), [16, 12]);
    let offered = set(&[[6, 4], [7, 4]]);
    let mut with = Editor::new(&stored("1-4", &old()), offered).unwrap();
    assert_eq!((*with.selection(), with.cursor()), (offered, [6, 4]));
    assert!(!with.is_dirty() && !with.can_save());
    with.mark(Some(Mark::Added));
    assert!(with.can_save());
}

#[test]
fn it_does_not_open_if_it_is_not_known_what_is_stored() {
    for state in [MaskState::Loading, MaskState::AreasUnreadable] {
        let mask = without_marks(state);
        assert_eq!(Editor::new(&mask, CellSet::default()), None, "{state:?}");
    }
    let forget: [fn(&mut MotionMaskDto); 9] = [
        |m| m.revision = None,
        |m| m.view = None,
        |m| m.read_in_block = None,
        |m| m.filter = None,
        |m| m.added = None,
        |m| m.removed = None,
        |m| m.locked = None,
        |m| m.not_watched = None,
        |m| m.columns = 64,
    ];
    for (n, forget) in forget.into_iter().enumerate() {
        let mut mask = stored("1-4", &old());
        forget(&mut mask);
        assert_eq!(Editor::new(&mask, CellSet::default()), None, "{n}");
    }
}

#[test]
fn a_mouse_selects_a_square_or_a_rectangle_and_takes_back_what_was_selected() {
    let mut e = editor();
    e.press([4, 4], false);
    assert_eq!(*e.selection(), set(&[[4, 4]]));
    assert!(!e.drag_to([4, 4]), "nothing new");
    assert!(e.drag_to([6, 5]));
    assert_eq!(*e.selection(), CellSet::rectangle([4, 4], [6, 5]));
    // Back again: what the rectangle has left is not selected any more.
    assert!(e.drag_to([3, 4]));
    assert_eq!(*e.selection(), CellSet::rectangle([3, 4], [4, 4]));
    e.release();
    assert!(!e.drag_to([9, 9]), "the pointer is up");
    // From a selected square it takes back.
    e.press([3, 4], false);
    assert_eq!(*e.selection(), set(&[[4, 4]]));
    e.release();
    // A new one is added to what there is.
    e.press([20, 20], false);
    e.release();
    assert_eq!(*e.selection(), set(&[[4, 4], [20, 20]]));
    e.press([1, 1], false);
    e.drag_to([5, 5]);
    e.cancel_drag();
    assert_eq!(
        *e.selection(),
        set(&[[4, 4], [20, 20]]),
        "the browser took it"
    );
    e.cancel_drag();
    e.clear_selection();
    assert!(e.selection().is_empty());
}

/// A finger covers several squares, so it only brings the frame near; the steps then find the square.
#[test]
fn a_finger_moves_the_frame_and_selects_only_by_dragging() {
    let mut e = editor();
    e.press([4, 4], true);
    e.release();
    assert!(e.selection().is_empty());
    assert_eq!(e.cursor(), [4, 4]);
    e.step([1, 0], false);
    e.step([0, -1], false);
    e.toggle();
    assert_eq!((*e.selection(), e.cursor()), (set(&[[5, 3]]), [5, 3]));
    e.toggle();
    assert!(e.selection().is_empty());
    e.press([8, 8], true);
    assert!(e.drag_to([9, 9]));
    e.release();
    assert_eq!(*e.selection(), CellSet::rectangle([8, 8], [9, 9]));
}

#[test]
fn the_keys_move_the_frame_to_the_edge_and_select_with_shift() {
    let mut e = editor();
    e.step([i32::MIN, 0], false);
    e.step([0, i32::MIN], false);
    assert_eq!(e.cursor(), [0, 0]);
    e.step([i32::MAX, 0], false);
    e.step([0, i32::MAX], false);
    assert_eq!(e.cursor(), [31, 23]);
    e.step([-1, 0], true);
    e.step([0, -1], true);
    assert_eq!(*e.selection(), CellSet::rectangle([30, 22], [31, 23]));
    e.step([1, 0], true);
    assert_eq!(*e.selection(), CellSet::rectangle([31, 22], [31, 23]));
    // Without Shift the selection stays, and the next one begins elsewhere.
    e.step([-5, 0], false);
    e.step([-1, 0], true);
    let both =
        CellSet::rectangle([31, 22], [31, 23]).union(&CellSet::rectangle([25, 22], [26, 22]));
    assert_eq!(*e.selection(), both);
}

/// Found in review: Shift and an arrow key left a drag behind, so a mouse that only passed over the picture selected on.
#[test]
fn the_pointer_and_the_keys_do_not_go_on_with_each_others_selection() {
    let chosen = CellSet::rectangle([4, 4], [5, 4]);
    let with_keys = || {
        let mut e = editor();
        e.press([4, 4], false);
        e.release();
        e.step([1, 0], true);
        assert_eq!(*e.selection(), chosen);
        e
    };
    let mut e = with_keys();
    assert!(!e.drag_to([20, 23]), "no button was pressed");
    assert_eq!((*e.selection(), e.cursor()), (chosen, [5, 4]));
    for end in [Editor::release, Editor::cancel_drag] {
        // A pointer that comes and goes ends nothing of the keys.
        let mut e = with_keys();
        end(&mut e);
        assert_eq!(*e.selection(), chosen);
        e.step([1, 1], true);
        assert_eq!(*e.selection(), CellSet::rectangle([4, 4], [6, 5]));
    }
    // A press begins anew, and so do the keys after it.
    let mut e = with_keys();
    e.press([10, 10], false);
    e.drag_to([11, 10]);
    e.step([0, 1], true);
    assert!(!e.drag_to([20, 20]), "the keys have taken over");
    // From the square in the frame, not from where the pointer began.
    let both = chosen.union(&set(&[[10, 10], [11, 10], [11, 11]]));
    assert_eq!(*e.selection(), both);
    e.press([1, 1], true);
    e.release();
    e.step([1, 0], true);
    let after = both.union(&CellSet::rectangle([1, 1], [2, 1]));
    assert_eq!(*e.selection(), after);
}

/// Something that uses up the selection.
type Use<'a> = &'a dyn Fn(&mut Editor);

/// A selection that was under way ends with what is done with it: the next one begins with nothing of it.
#[test]
fn nothing_goes_on_with_a_selection_that_was_used() {
    let other_view = MotionMaskDto {
        view: Some("2".to_owned()),
        ..stored("2-0", &old())
    };
    let uses: [(&str, Use<'_>); 3] = [
        ("marked", &|e| e.mark(Some(Mark::Locked))),
        ("saved", &|e| {
            let _ = e.save().unwrap();
            e.save_failed(&failure(ApiError::Status(503), Some("unavailable")));
            e.selection = CellSet::default();
        }),
        ("another view", &|e| {
            let _ = e.see(&other_view);
            e.load_newer();
        }),
    ];
    for (name, used) in uses {
        for with_keys in [false, true] {
            let mut e = added(&[[1, 1]]);
            e.press([4, 4], false);
            if with_keys {
                e.release();
                e.step([1, 0], true);
            }
            used(&mut e);
            assert!(!e.drag_to([9, 9]) && e.selection().is_empty(), "{name}");
            let from = e.cursor();
            e.step([1, 0], true);
            let [column, row] = from;
            let next = CellSet::rectangle(from, [column + 1, row]);
            assert_eq!(*e.selection(), next, "{name}, {with_keys}");
        }
    }
}

/// What was drawn for the old view of a camera never gets onto the new one (ADR 0017 section 4, "A mask belongs to one view").
#[test]
fn changes_for_another_view_of_the_camera_cannot_be_kept() {
    let other = |marks: &Marks| MotionMaskDto {
        view: Some("2".to_owned()),
        ..stored("2-0", marks)
    };
    let refused = |code| {
        let (mut e, _) = saving();
        e.save_failed(&failure(ApiError::Status(code), None));
        e
    };
    let mut conflict = refused(409);
    assert!(!conflict.see(&stored("1-9", &Marks::default())) && conflict.can_go_on());
    for (why, mut e) in [
        ("nobody has saved yet", added(&[[11, 10]])),
        ("refused", refused(409)),
        ("without an answer", refused(500)),
        ("before the choice", conflict),
    ] {
        // Equal marks are no sign that the save has come through.
        let mine = *e.areas().marks();
        assert!(!e.see(&other(&mine)), "{why}");
        assert!(!e.see(&other(&Marks::default())), "{why}");
        assert!(
            e.has_conflict() && !e.can_go_on() && !e.can_save() && !e.can_edit(),
            "{why}"
        );
        assert!(e.note().contains("another view"), "{why}: {}", e.note());
        assert!(!e.note().contains("somewhere else"), "{why}: {}", e.note());
        let before = e.clone();
        e.go_on();
        assert_eq!(e, before, "{why}");
        e.load_newer();
        assert_eq!(*e.areas().marks(), Marks::default());
        assert!(e.can_edit() && !e.is_dirty() && !e.can_undo(), "{why}");
        e.selection = set(&[[1, 1]]);
        e.mark(Some(Mark::Added));
        assert_eq!(e.save().unwrap().revision, "2-0", "{why}");
    }
}

/// Without changes there is nothing to lose and nothing to decide (#942): the editing goes on with the present areas.
#[test]
fn without_changes_another_view_is_taken_over_at_once() {
    let theirs = marks(&[[20, 20]], &[], &[[5, 5]]);
    let other = MotionMaskDto {
        view: Some("2".to_owned()),
        ..stored("2-3", &theirs)
    };
    let mut undone = added(&[[11, 10]]);
    undone.undo();
    let mut selecting = editor();
    selecting.press([4, 4], false);
    for mut e in [editor(), undone, selecting] {
        assert!(!e.see(&other));
        assert_eq!(e.note(), "This camera shows another view now.");
        assert!(!e.has_conflict() && !e.has_failed() && !e.is_dirty() && !e.can_undo());
        assert!(e.can_edit() && e.selection().is_empty() && !e.is_dragging());
        assert_eq!(*e.areas().marks(), theirs);
        e.toggle();
        e.mark(Some(Mark::NotWatched));
        assert_eq!(e.save().unwrap().revision, "2-3");
    }
    // Of the same view nothing is taken over without a word: the save says it then.
    let mut same = editor();
    assert!(!same.see(&stored("1-9", &theirs)));
    assert_eq!((*same.areas().marks(), same.note()), (old(), ""));
}

#[test]
fn marks_replace_each_other_and_each_step_can_be_undone() {
    let mut e = editor();
    assert!(!e.can_mark() && !e.can_undo());
    e.mark(Some(Mark::Added));
    assert!(!e.can_undo(), "nothing was selected");
    let cells = [[10, 10], [20, 20], [30, 3], [1, 1]];
    let mut seen = vec![*e.areas().marks()];
    for (mark, after) in [
        (Some(Mark::Added), marks(&cells, &[], &[])),
        (Some(Mark::Removed), marks(&[], &cells, &[])),
        (Some(Mark::Locked), marks(&[], &[], &cells)),
        (None, Marks::default()),
    ] {
        e.selection = set(&cells);
        e.mark(mark);
        assert_eq!(*e.areas().marks(), after, "{mark:?}");
        assert!(e.selection().is_empty() && e.is_dirty());
        assert!(e.note().starts_with("4 squares: ") && e.note().ends_with("Not saved yet."));
        seen.push(after);
    }
    // What is so already is no step.
    e.selection = set(&[[1, 1]]);
    e.mark(None);
    assert_eq!(e.note(), "1 square: nothing to change.");
    while let Some(after) = seen.pop() {
        assert_eq!(
            (*e.areas().marks(), e.can_undo()),
            (after, !seen.is_empty())
        );
        e.undo();
    }
    assert!(!e.is_dirty());
    assert!(e.note().contains("as they were saved"));
    e.selection = set(&[[1, 1]]);
    e.mark(Some(Mark::Added));
    e.selection = set(&[[2, 1]]);
    e.mark(Some(Mark::Added));
    e.undo();
    assert_eq!(e.note(), "One step undone. Not saved yet.");
}

#[test]
fn only_so_many_steps_are_kept() {
    let mut e = editor();
    for step in 0..=MOST_STEPS {
        e.selection = set(&[[1, 1]]);
        e.mark(if step % 2 == 0 {
            Some(Mark::Added)
        } else {
            None
        });
    }
    assert_eq!(e.steps.len(), MOST_STEPS);
    for _ in 0..MOST_STEPS {
        e.undo();
    }
    // The first step is the one that was forgotten.
    assert!(!e.can_undo() && e.is_dirty());
}

#[test]
fn a_save_names_the_state_from_which_the_editing_began() {
    let mut e = added(&[[11, 10], [20, 20]]);
    // The page has read again meanwhile: what was learned and the mode are new, and so is the revision.
    let mut newer = stored("1-5", &marks(&[], &[], &[[0, 0]]));
    (newer.mode, newer.read_in_block, newer.filter) =
        (Some(MaskMode::Infrared), Some(9), Some(false));
    newer.learned.day.clear();
    assert!(!e.see(&newer));
    assert_eq!(e.areas().mode(), MaskMode::Infrared);
    assert_eq!(e.areas().cells(Kind::Learned), CellSet::default());
    let request = e.save().unwrap();
    assert_eq!(
        request,
        MotionMaskRequest {
            revision: "1-4".to_owned(),
            read_in_block: 7,
            filter: true,
            added: set(&[[10, 10], [11, 10], [20, 20]]).list(),
            removed: Vec::new(),
            locked: set(&[[30, 3]]).list(),
            not_watched: Vec::new(),
        }
    );
    assert!(e.is_saving() && e.save().is_none());
}

/// While the server has the changes they stay as they were sent.
#[test]
fn nothing_can_be_changed_while_a_save_is_under_way() {
    let (mut e, _) = saving();
    for _ in 0..3 {
        let (sent, selection, cursor) = (*e.areas().marks(), *e.selection(), e.cursor());
        e.press([1, 1], false);
        e.drag_to([5, 5]);
        e.step([1, 1], true);
        e.step([1, 1], false);
        e.toggle();
        e.clear_selection();
        e.mark(Some(Mark::Locked));
        e.undo();
        assert_eq!(
            (*e.areas().marks(), *e.selection(), e.cursor()),
            (sent, selection, cursor)
        );
        assert!(!e.can_edit() && !e.can_mark() && !e.can_undo() && !e.can_save());
        assert!(e.is_dirty());
        if e.is_saving() {
            e.save_failed(&failure(ApiError::Status(409), Some("outdated")));
        } else {
            let _ = e.see(&stored("1-5", &Marks::default()));
        }
    }
    assert!(e.has_conflict());
}

#[test]
fn a_refused_save_keeps_the_changes_and_says_why() {
    for (status, code, why) in [
        (403, Some("forbidden"), "only an administrator"),
        (403, Some("csrf_failed"), "Save again."),
        (503, Some("unavailable"), "in a moment"),
        (413, None, "did not accept"),
    ] {
        let (mut e, _) = saving();
        e.save_failed(&failure(ApiError::Status(status), code));
        assert!(e.can_save() && e.has_failed(), "{status}");
        assert!(
            e.note().starts_with("Not saved: ") && e.note().contains(why),
            "{}",
            e.note()
        );
        assert!(e.note().ends_with("Your changes are still here."));
        // The next step begins without the failure.
        let mut marked = e.clone();
        marked.selection = set(&[[1, 1]]);
        marked.mark(Some(Mark::Locked));
        e.undo();
        assert!(!e.has_failed() && !marked.has_failed());
    }
}

/// The server begins a change within 5 s or drops it. One look can come early, when the page is seen again.
#[test]
fn the_old_state_counts_only_after_the_server_has_given_up() {
    assert!(i32::from(OLD_LOOKS - 1) * crate::event_filter::POLL_MS > 5000);
}

/// Ruling 6: read again and compare.
#[test]
fn a_lost_answer_is_not_known_until_the_reads_tell() {
    for error in [
        failure(ApiError::Transport(TransportError::Network), None),
        failure(ApiError::Decode, None),
        failure(ApiError::TooLarge, None),
        failure(ApiError::Status(500), None),
        failure(ApiError::Status(503), Some("not_known_yet")),
    ] {
        let (mut e, _) = saving();
        let mine = *e.areas().marks();
        e.save_failed(&error);
        assert!(
            e.is_unconfirmed() && !e.has_failed() && e.is_dirty(),
            "{error:?}"
        );
        assert!(!e.see(&without_marks(MaskState::Loading)), "not known yet");
        for _ in 1..OLD_LOOKS {
            assert!(!e.see(&stored("1-4", &old())));
            assert!(e.is_unconfirmed());
        }
        let mut late = e.clone();
        assert!(!e.see(&stored("1-4", &old())));
        assert!(e.can_save() && e.has_failed(), "it had no effect");
        assert!(late.see(&stored("1-5", &mine)), "it is stored");
        // Somebody else has saved something else, before it or after it.
        assert!(!late.see(&stored("1-6", &old())));
        assert!(late.has_conflict() && late.can_go_on());
        // It may have been saved before theirs, so nothing is claimed.
        assert!(
            late.note().contains("Nobody knows whether"),
            "{}",
            late.note()
        );
        assert!(!late.note().contains("Not saved"), "{}", late.note());
        let said = late.note().to_owned();
        assert!(!late.see(&stored("1-7", &Marks::default())));
        assert_eq!(late.note(), said, "newer still");
        late.load_newer();
        assert_eq!(*late.areas().marks(), Marks::default());
    }
    let (mut e, _) = saving();
    e.save_failed(&failure(ApiError::Status(500), None));
    assert!(!e.see(&without_marks(MaskState::AreasUnreadable)));
    assert!(e.can_save() && e.has_failed());
    assert!(e.note().starts_with("Nobody knows"), "{}", e.note());
}

#[test]
fn a_conflict_ends_with_the_choice_of_the_user() {
    let newer = marks(&[[10, 10], [11, 10]], &[], &[[30, 3], [5, 5]]);
    let conflict = || {
        // The lock is taken away, and a square is removed that somebody else adds.
        let mut e = editor();
        e.selection = set(&[[30, 3]]);
        e.mark(None);
        e.selection = set(&[[11, 10]]);
        e.mark(Some(Mark::Removed));
        e.toggle();
        let _ = e.save().unwrap();
        e.save_failed(&failure(ApiError::Status(409), Some("outdated")));
        assert!(e.is_outdated());
        assert!(!e.see(&without_marks(MaskState::Loading)) && e.is_outdated());
        assert!(!e.see(&stored("1-9", &newer)));
        assert!(e.has_conflict() && e.can_go_on() && e.is_dirty() && !e.is_outdated());
        assert!(
            e.note().starts_with("Not saved: ") && e.note().contains("Nothing was overwritten")
        );
        e
    };
    let mut load = conflict();
    load.load_newer();
    assert_eq!(*load.areas().marks(), newer);
    assert!(!load.is_dirty() && !load.can_undo() && load.can_edit());
    assert!(load.selection().is_empty());

    let mut go_on = conflict();
    go_on.go_on();
    // Everything else of theirs is there, so nothing of it is overwritten.
    let after = marks(&[[10, 10]], &[[11, 10]], &[[5, 5]]);
    assert_eq!(*go_on.areas().marks(), after);
    assert!(
        go_on
            .note()
            .contains("1 square changed by both: yours count there."),
        "{}",
        go_on.note()
    );
    assert_eq!(go_on.clone().save().unwrap().revision, "1-9");
    go_on.undo();
    assert_eq!(
        *go_on.areas().marks(),
        marks(&[[10, 10], [11, 10]], &[], &[[5, 5]])
    );
    go_on.undo();
    assert_eq!(*go_on.areas().marks(), newer);
    assert!(!go_on.is_dirty() && !go_on.can_undo());

    // What both did alike is no quarrel.
    let (mut alike, _) = saving();
    alike.save_failed(&failure(ApiError::Status(409), None));
    assert!(!alike.see(&stored(
        "1-9",
        &marks(&[[10, 10], [11, 10], [1, 1]], &[], &[])
    )));
    alike.go_on();
    assert!(
        !alike.note().contains("changed by both"),
        "{}",
        alike.note()
    );

    // Newer still, before the choice.
    let mut later = conflict();
    assert!(!later.see(&stored("2-1", &Marks::default())));
    later.load_newer();
    assert_eq!(*later.areas().marks(), Marks::default());

    // Without a conflict there is no choice.
    let mut none = added(&[[1, 1]]);
    let before = none.clone();
    none.load_newer();
    none.go_on();
    assert_eq!(none, before);
}

#[test]
fn a_refused_save_that_turns_out_otherwise() {
    let outdated = || {
        let (mut e, _) = saving();
        e.save_failed(&failure(ApiError::Status(409), Some("loading")));
        e
    };
    let mut e = outdated();
    assert!(!e.see(&stored("1-4", &old())), "the server was not ready");
    assert!(e.can_save() && e.has_failed());
    let mut e = outdated();
    let mine = *e.areas().marks();
    assert!(e.see(&stored("1-5", &mine)), "somebody has done the same");
    let mut e = outdated();
    assert!(!e.see(&without_marks(MaskState::AreasUnreadable)));
    assert!(e.can_save() && e.note().contains("cannot read the saved areas"));
    // Its marks are known all the same: they are those of the user.
    assert!(e.areas().words().summary[0].contains("the ignored areas cover"));
}

#[test]
fn a_page_that_comes_back_goes_on_with_the_changes() {
    let mut e = added(&[[1, 1]]);
    e.press([4, 4], false);
    e.resume();
    assert!(e.can_save() && !e.drag_to([5, 5]));
    assert!(e.note().contains("not saved"));
    let (mut e, _) = saving();
    e.resume();
    assert!(e.is_unconfirmed(), "nobody heard the answer");
    e.save_failed(&failure(ApiError::Status(409), None));
    e.resume();
    assert!(e.is_outdated());
}

#[test]
fn too_much_is_warned_of_with_the_mode() {
    let wide = |cells: CellSet, mode: MaskMode| {
        let mut mask = stored("1-4", &Marks::default());
        let learned = vec![LearnedAreaDto {
            cells: cells.list(),
            new: false,
        }];
        (mask.learned.day, mask.learned.infrared) = match mode {
            MaskMode::Day => (learned, Vec::new()),
            MaskMode::Infrared => (Vec::new(), learned),
        };
        Editor::new(&mask, CellSet::rectangle([0, 11], [15, 11])).unwrap()
    };
    // 16 x 12 squares after growing: a quarter. One more row is too much.
    let quarter = CellSet::rectangle([0, 0], [14, 10]);
    for (mode, when) in [
        (MaskMode::Day, "By day more"),
        (MaskMode::Infrared, "at night, more"),
    ] {
        let mut e = wide(quarter, mode);
        assert_eq!(e.warning(), None);
        e.mark(Some(Mark::Added));
        let warning = e.warning().unwrap();
        assert!(
            warning.contains(when) && !warning.contains("By day and"),
            "{warning}"
        );
        assert!(e.can_save(), "it is allowed");
    }
    let mut both = added(&[]);
    both.selection = CellSet::rectangle([0, 0], [31, 9]);
    both.mark(Some(Mark::Added));
    assert!(
        both.warning()
            .unwrap()
            .contains("By day and in infrared more")
    );
}

/// More than half is warned of, and a tenth is the least that the server takes.
#[test]
fn what_is_not_watched_has_two_limits() {
    let with = |last: [u32; 2], more: u32| {
        let mut e = Editor::new(&stored("1-4", &Marks::default()), CellSet::default()).unwrap();
        e.selection = CellSet::rectangle([0, 0], last);
        if more > 0 {
            let rest = CellSet::rectangle([0, last[1] + 1], [more - 1, last[1] + 1]);
            e.selection = e.selection.union(&rest);
        }
        e.mark(Some(Mark::NotWatched));
        (e.warning(), e.can_save(), e)
    };
    let (half, can_save, _) = with([31, 11], 0); // 384 squares
    assert_eq!((half, can_save), (None, true));
    let (more, can_save, _) = with([31, 11], 1);
    let more = more.unwrap();
    assert!(more.contains("More than half") && more.contains("people neither"));
    assert!(can_save, "it is allowed");
    let (fewest, can_save, mut most) = with([31, 20], 19); // 691 squares
    assert!(can_save && fewest.unwrap().starts_with("More than half"));
    assert_eq!(most.save().unwrap().not_watched.len(), 691);
    let (too_few, can_save, mut e) = with([31, 20], 20);
    let too_few = too_few.unwrap();
    assert!(
        too_few.contains("cannot be saved: only 76 squares") && too_few.contains("at least 77"),
        "{too_few}"
    );
    assert!(!can_save && e.can_undo());
    assert_eq!(e.save(), None);
}

/// One warning does not hide the other.
#[test]
fn both_warnings_are_told() {
    let mut e = Editor::new(&stored("1-4", &Marks::default()), CellSet::default()).unwrap();
    e.selection = CellSet::rectangle([0, 0], [31, 12]);
    e.mark(Some(Mark::NotWatched));
    e.selection = CellSet::rectangle([0, 14], [31, 22]);
    e.mark(Some(Mark::Added));
    let warning = e.warning().unwrap();
    assert!(warning.contains("More than half") && warning.contains("Too large: By day and"));
    assert!(warning.contains("squares that are not watched have no effect"));
}

/// An old page cannot say all that the server asks for, and only a new one helps. What that costs is told.
#[test]
fn a_change_that_the_server_does_not_understand_needs_a_new_page() {
    let (mut e, _) = saving();
    e.save_failed(&failure(ApiError::Status(400), None));
    assert!(e.can_save() && e.has_failed() && e.is_dirty());
    assert_eq!(
        e.note(),
        "Not saved: the server did not accept the change. Your changes are still here. Reload the page and try again. Reloading loses them."
    );
}

#[test]
fn the_frame_is_told_in_words() {
    let mut e = editor();
    e.cursor = [11, 10];
    assert_eq!(
        e.place_text(),
        "Column 12 of 32, row 11 of 24, in the middle: Around them. Nothing is selected."
    );
    e.toggle();
    e.step([-11, -10], false);
    assert_eq!(
        e.place_text(),
        "Column 1 of 32, row 1 of 24, at the top left: No area. 1 square selected."
    );
    e.toggle();
    assert!(
        e.place_text()
            .ends_with("No area, selected. 2 squares selected.")
    );
}

/// The meaning is in the words, so each tool has its own, and none promises that nobody is missed.
#[test]
fn each_tool_has_its_own_words() {
    for of in [
        |t: Tool| t.name,
        |t: Tool| t.label,
        |t: Tool| t.meaning,
        |t: Tool| t.done,
    ] {
        let words: std::collections::BTreeSet<_> = TOOLS.map(|mark| of(tool(mark))).into();
        assert_eq!(words.len(), 5);
    }
    assert_eq!(TOOLS[0], Some(Mark::NotWatched));
    let not_watched = tool(Some(Mark::NotWatched));
    assert_eq!(not_watched.label, "Do not watch here");
    for words in [
        "people neither",
        "Recording goes on",
        "one square larger",
        "very faint movement can be missed then",
        "Leave at least one square between it and a hedge",
    ] {
        assert!(not_watched.meaning.contains(words), "{words}");
    }
    // A car on a road moves too far for an added area (ADR 0017, R0 and R2), so nobody may be told otherwise.
    let added = tool(Some(Mark::Added));
    for words in [
        "sway in one place",
        "does not hide cars that drive through",
        "a person who stays in here",
    ] {
        assert!(added.meaning.contains(words), "{words}");
    }
    for words in [added.label, added.done] {
        assert!(
            words.contains("swaying") && !words.contains("movement"),
            "{words}"
        );
    }
    assert!(
        tool(Some(Mark::Removed))
            .meaning
            .contains("14 days of video")
    );
    // A square beside an area is ignored too, also without a mark of its own.
    assert!(
        tool(None)
            .meaning
            .contains("Beside an ignored area it is still ignored")
    );
}

fn any_marks() -> impl Strategy<Value = Marks> {
    let mark = prop::sample::select(vec![
        None,
        Some(Mark::Added),
        Some(Mark::Removed),
        Some(Mark::Locked),
        Some(Mark::NotWatched),
    ]);
    prop::collection::vec((0..4_u32, 0..3_u32, mark), 0..12).prop_map(|cells| {
        let cells = cells.into_iter();
        cells.fold(Marks::default(), |all, (column, row, mark)| {
            all.with(&set(&[[column, row]]), mark)
        })
    })
}

proptest! {
    /// Square by square: mine where I changed something, else theirs. And no square has two marks.
    #[test]
    fn changes_on_top_of_newer_areas_lose_nothing_of_either(
        old in any_marks(), mine in any_marks(), newer in any_marks()
    ) {
        let of = |marks: &Marks, cell| [
            marks.added.contains(cell),
            marks.removed.contains(cell),
            marks.locked.contains(cell),
            marks.not_watched.contains(cell),
        ];
        let after = mine.onto(&old, &newer);
        for column in 0..4 {
            for row in 0..3 {
                let cell = [column, row];
                let has_changed = of(&mine, cell) != of(&old, cell);
                prop_assert_eq!(mine.changed(&old).contains(cell), has_changed);
                let want = of(if has_changed { &mine } else { &newer }, cell);
                prop_assert_eq!(of(&after, cell), want);
                prop_assert!(want.iter().filter(|is| **is).count() <= 1);
            }
        }
    }
}
