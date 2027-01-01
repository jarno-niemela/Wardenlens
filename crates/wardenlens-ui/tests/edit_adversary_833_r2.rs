//! Attacks on round 2 of the editor of the ignored areas (task #833): the camera comes to show another view at any moment of an edit,
//! also when nothing was changed, and the page that is closed in between.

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
use wardenlens_ui::event_filter::Page;
use wardenlens_ui::mask_areas::{CellSet, Mark, Marks};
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

fn mark_cells(editor: &mut Editor, [from, to]: [[u32; 2]; 2], mark: Option<Mark>) {
    editor.clear_selection();
    editor.press(from, false);
    editor.drag_to(to);
    editor.release();
    editor.mark(mark);
}

fn marks_of(request: &MotionMaskRequest) -> Marks {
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

/// A server with the rule of the real one: a write with an old revision is refused. It remembers for which view each square that
/// the page sent was drawn.
struct Server {
    view: u32,
    revision: u32,
    marks: Marks,
}

impl Server {
    fn read(&self) -> MotionMaskDto {
        view(self.view, self.revision, &self.marks)
    }
}

/// Edits, saves, lost answers, other admins and other views in any order. A square that the user marked for one view is never stored
/// for another, the editor never claims a save that did not happen, and a way out is always there.
#[test]
#[expect(
    clippy::too_many_lines,
    reason = "one arm for each thing that can happen"
)]
fn nothing_drawn_for_one_view_is_ever_stored_for_another() {
    let (mut views_seen, mut saves, mut taken_over) = (0, 0, 0);
    for seed in 1..=3_000_u64 {
        let mut dice = Dice(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let mut server = Server {
            view: 1,
            revision: 1,
            marks: Marks::default(),
        };
        let mut page = Page::default();
        let ticket = page.read_started().unwrap();
        assert!(page.read_ended(ticket, Ok(server.read()), 0));
        page.edit_areas(CellSet::default());
        // The view that the user saw when the marks were drawn.
        let mut drawn_for = 1;
        for step in 0..30 {
            let at = format!("seed {seed}, step {step}");
            match dice.roll(8) {
                0..=2 => {
                    let (cells, mark) = dice.step();
                    page.change_areas(|e| mark_cells(e, cells, mark));
                }
                3 => {
                    let ([from, to], mark) = dice.step();
                    server.marks = server.marks.with(&CellSet::rectangle(from, to), mark);
                    server.revision += 1;
                }
                4 => {
                    if dice.roll(3) == 0 {
                        (server.view, server.revision, server.marks) =
                            (server.view + 1, 1, Marks::default());
                    }
                }
                5 => {
                    if let Some(request) = page.save_areas() {
                        let is_taken =
                            request.revision == format!("{}-{}", server.view, server.revision);
                        if is_taken {
                            assert_eq!(
                                drawn_for, server.view,
                                "{at}: stored for a view for which it was not drawn"
                            );
                            server.marks = marks_of(&request);
                            server.revision += 1;
                            saves += 1;
                        }
                        let answer = match (is_taken, dice.roll(3)) {
                            (_, 0) => {
                                Err(failed(ApiError::Transport(TransportError::Network), None))
                            }
                            (true, _) => Ok(server.read()),
                            (false, _) => Err(failed(ApiError::Status(409), Some("outdated"))),
                        };
                        page.areas_ended(answer, 0);
                    }
                }
                6 => {
                    // The sign-in ends, and the page comes back.
                    if let Some(editor) = page.keep_editor() {
                        page = Page::default();
                        page.resume_editor(editor);
                    }
                }
                _ => {
                    let had_editor = page.editor().is_some();
                    let mine = page.editor().map(|e| *e.areas().marks());
                    let is_clean = page.editor().is_some_and(|e| !e.is_dirty());
                    if let Some(ticket) = page.read_started() {
                        let _ = page.read_ended(ticket, Ok(server.read()), 0);
                    }
                    if had_editor && page.editor().is_none() {
                        assert_eq!(mine, Some(server.marks), "{at}: called saved");
                        assert_eq!(
                            drawn_for, server.view,
                            "{at}: called saved for another view"
                        );
                    }
                    // Without changes the areas of the new view are taken over at once (#942).
                    if let Some(editor) = page.editor()
                        && drawn_for != server.view
                        && is_clean
                    {
                        taken_over += 1;
                        assert!(editor.can_edit() && !editor.is_dirty(), "{at}");
                        assert_eq!(*editor.areas().marks(), server.marks, "{at}");
                        drawn_for = server.view;
                    }
                    if let Some(editor) = page.editor()
                        && drawn_for != server.view
                    {
                        views_seen += 1;
                        assert!(
                            editor.has_conflict() && !editor.can_go_on() && !editor.can_save(),
                            "{at}"
                        );
                    }
                    // What the page offers leads on.
                    if page.editor().is_some_and(Editor::has_conflict) {
                        if dice.roll(2) == 0 {
                            page.change_areas(Editor::go_on);
                        }
                        if page.editor().is_some_and(Editor::has_conflict) {
                            page.change_areas(Editor::load_newer);
                            assert!(!page.has_unsaved_areas(), "{at}");
                            drawn_for = server.view;
                        }
                        assert!(
                            page.editor().is_some_and(Editor::can_edit),
                            "{at}: no way out"
                        );
                    }
                }
            }
            if page.editor().is_none() {
                if let Some(ticket) = page.read_started() {
                    let _ = page.read_ended(ticket, Ok(server.read()), 0);
                }
                page.edit_areas(CellSet::default());
                drawn_for = server.view;
            }
        }
    }
    assert!(
        views_seen > 500 && saves > 500 && taken_over > 100,
        "the dice reach what they should: {views_seen}, {saves}, {taken_over}"
    );
}

/// Somebody has opened the editor and changed nothing. There is nothing of theirs that could be lost or not be saved, so the page
/// must not say that there is.
#[test]
fn without_changes_another_view_is_not_told_as_a_loss_of_changes() {
    let mut editor = Editor::new(&view(1, 1, &Marks::default()), CellSet::default()).unwrap();
    assert!(!editor.is_dirty());
    assert!(!editor.see(&view(2, 1, &Marks::default())));
    assert!(!editor.is_dirty());
    assert!(!editor.note().contains("Your changes"), "{}", editor.note());
}
