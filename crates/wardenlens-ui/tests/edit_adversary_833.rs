//! Attacks on the edit of the ignored areas (task #833) over its public pure half: two admins against a model server, and words
//! beside what the same page shows.

#![cfg(not(target_arch = "wasm32"))]
#![expect(
    clippy::unwrap_used,
    clippy::arithmetic_side_effects,
    reason = "integration-test helpers outside #[test] fns; clippy.toml's in-test allowances do not reach them"
)]

use wardenlens_ui::api::client::{ApiError, CallFailure, TransportError};
use wardenlens_ui::api::types::{
    CountsDto, FilteredDto, LearnedDto, MaskMode, MaskState, MotionMaskDto, MotionMaskRequest,
};
use wardenlens_ui::mask_areas::{CellSet, Mark, Marks};
use wardenlens_ui::mask_edit::{Editor, tool};

fn view(revision: u32, marks: &Marks) -> MotionMaskDto {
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
        revision: Some(format!("1-{revision}")),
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

fn failed(error: ApiError, code: Option<&str>) -> CallFailure {
    CallFailure {
        error,
        code: code.map(str::to_owned),
        retry_after: None,
    }
}

fn mark_cells(editor: &mut Editor, [from, to]: [[u32; 2]; 2], mark: Option<Mark>) {
    editor.clear_selection();
    editor.press(from, false);
    editor.drag_to(to);
    editor.release();
    editor.mark(mark);
}

fn of(request: &MotionMaskRequest) -> Marks {
    Marks {
        added: CellSet::of(&request.added).unwrap(),
        removed: CellSet::of(&request.removed).unwrap(),
        locked: CellSet::of(&request.locked).unwrap(),
        not_watched: CellSet::of(&request.not_watched).unwrap(),
    }
}

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        u32::try_from(self.0 % u64::from(sides)).unwrap()
    }

    fn step(&mut self) -> ([[u32; 2]; 2], Option<Mark>) {
        let cell = [self.roll(6), self.roll(6)];
        let to = [cell[0] + self.roll(3), cell[1] + self.roll(3)];
        let marks = [
            Some(Mark::Added),
            Some(Mark::Removed),
            Some(Mark::Locked),
            None,
        ];
        let mark = *marks.get(usize::try_from(self.roll(4)).unwrap()).unwrap();
        ([cell, to], mark)
    }
}

/// Whatever two admins do and however often the save meets a newer state: what is stored at the end is, square by square, the own
/// change where the user changed something, and that of the other one everywhere else. And undo leads back to the newer areas.
#[test]
fn a_save_on_top_of_newer_areas_takes_nothing_away_that_the_user_did_not_change() {
    for seed in 1..=2_000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut server = Marks::default();
        for _ in 0..3 {
            let ([from, to], mark) = dice.step();
            server = server.with(&CellSet::rectangle(from, to), mark);
        }
        let mut revision = 1;
        let old = server;
        let mut editor = Editor::new(&view(revision, &server), CellSet::default()).unwrap();
        for _ in 0..4 {
            let (cells, mark) = dice.step();
            mark_cells(&mut editor, cells, mark);
        }
        if !editor.is_dirty() {
            continue;
        }
        let mine = *editor.areas().marks();
        let own = mine.changed(&old);
        for _ in 0..dice.roll(3) {
            let ([from, to], mark) = dice.step();
            server = server.with(&CellSet::rectangle(from, to), mark);
            revision += 1;
        }
        let other = server;
        let request = editor.save().unwrap();
        let mut is_over = false;
        if request.revision == format!("1-{revision}") {
            server = of(&request);
            is_over = true;
        } else {
            editor.save_failed(&failed(ApiError::Status(409), Some("outdated")));
            is_over |= editor.see(&view(revision, &server));
        }
        if !is_over {
            assert!(editor.has_conflict(), "seed {seed}");
            let mut undone = editor.clone();
            editor.go_on();
            undone.go_on();
            while undone.can_undo() {
                undone.undo();
            }
            assert_eq!(*undone.areas().marks(), other, "seed {seed}: undo");
            if let Some(request) = editor.save() {
                assert_eq!(request.revision, format!("1-{revision}"), "seed {seed}");
                server = of(&request);
            } else {
                server = *editor.areas().marks();
            }
        }
        for cell in CellSet::rectangle([0, 0], [31, 23]).list() {
            let of_marks =
                |m: &Marks| [&m.added, &m.removed, &m.locked].map(|s| s.contains(cell.0));
            let expected = if own.contains(cell.0) { &mine } else { &other };
            assert_eq!(
                of_marks(&server),
                of_marks(expected),
                "seed {seed}: {cell:?}"
            );
        }
    }
}

/// The answer to the save is lost, and somebody else saves after it. The own changes are stored, or were: nobody can know, so the
/// page must not say that they are not.
#[test]
fn a_lost_answer_with_a_later_change_of_somebody_else_is_not_called_not_saved() {
    let old = Marks::default();
    let mut editor = Editor::new(&view(1, &old), CellSet::default()).unwrap();
    mark_cells(&mut editor, [[3, 3], [3, 3]], Some(Mark::Locked));
    let saved = of(&editor.save().unwrap());
    editor.save_failed(&failed(ApiError::Transport(TransportError::Network), None));
    // Stored as revision 2; then another admin adds an area far away.
    let newer = saved.with(&CellSet::rectangle([20, 20], [21, 20]), Some(Mark::Added));
    assert!(!editor.see(&view(3, &newer)));
    assert!(editor.has_conflict());
    let note = editor.note();
    assert!(!note.starts_with("Not saved"), "{note}");
}

/// The neighbours of an added area are ignored too. So a square whose own mark was taken away beside one is still ignored,
/// though nothing at all is learned.
#[test]
fn taking_a_mark_away_does_not_promise_that_only_what_is_learned_counts() {
    let mut editor = Editor::new(&view(1, &Marks::default()), CellSet::default()).unwrap();
    mark_cells(&mut editor, [[10, 10], [12, 10]], Some(Mark::Added));
    mark_cells(&mut editor, [[11, 10], [11, 10]], None);
    assert!(editor.areas().ignored(MaskMode::Day).contains([11, 10]));
    let meaning = tool(None).meaning;
    assert!(
        !meaning.contains("Only what the filter has learned counts"),
        "{meaning}"
    );
}
