//! What an admin does to the areas of the motion mask before they are saved (task #833, ADR 0017 sections 4 and 8): the selected
//! squares, the marks, undo, and how the save goes. Pure; [`crate::event_filter::Page`] holds it, `mask_editor.rs` draws it.
//!
//! ```text
//!               save               200
//! editing ------------> on its way ---> closed
//!    ^  ^                 |  |  '--- refused ------> editing, and why
//!    |  '-- not saved --- |  '--- no answer --> read again and again --> closed, if it is stored
//!    |                    '------ 409 --> read --.        |
//!    '--- load the newer areas, or go on <-------+--------'  the areas are newer
//! ```
//!
//! **Nothing but the user changes what is being edited.** A read of the page brings what was learned and the mode, never a mark.
//! The save names the state from which the editing began, so the server refuses it if somebody else was faster.

use crate::api::client::{ApiError, CallFailure};
use crate::api::types::{MaskMode, MotionMaskDto, MotionMaskRequest};
use crate::mask_areas::{
    Areas, COLUMNS, CellSet, Kind, LEAST_WATCHED, Mark, Marks, ROWS, View, place_of,
};

/// After an unanswered save, so many reads must show the old state before it counts as not saved: together they take longer than
/// the 5 s in which the server begins a change or drops it.
const OLD_LOOKS: u8 = 3;

/// So many steps can be undone.
const MOST_STEPS: usize = 200;

/// What the server had stored when it was read, as far as a save must name it.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Base {
    revision: String,
    /// The view of the camera for which the marks are.
    view: String,
    read_in_block: u32,
    filter: bool,
    marks: Marks,
}

impl Base {
    fn of(mask: &MotionMaskDto, areas: &Areas) -> Option<Self> {
        // Without one of the lists it is not known what is stored.
        let _ = (
            mask.added.as_ref()?,
            mask.removed.as_ref()?,
            mask.locked.as_ref()?,
            mask.not_watched.as_ref()?,
        );
        Some(Self {
            revision: mask.revision.clone()?,
            view: mask.view.clone()?,
            read_in_block: mask.read_in_block?,
            filter: mask.filter?,
            marks: *areas.marks(),
        })
    }
}

/// A selection that is under way.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Drag {
    from: [u32; 2],
    /// What was selected before.
    before: CellSet,
    /// Whether it selects or takes back.
    selects: bool,
}

impl Drag {
    /// What is selected once it has come to `cell`.
    fn to(&self, cell: [u32; 2]) -> CellSet {
        let cells = CellSet::rectangle(self.from, cell);
        if self.selects {
            self.before.union(&cells)
        } else {
            self.before.difference(&cells)
        }
    }
}

/// How the save has come along.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Save {
    /// None is under way.
    Idle,
    Saving,
    /// Refused because the areas were not up to date: waits for the newest ones.
    Outdated,
    /// It may still come.
    Unconfirmed {
        /// How many reads have shown the old state since.
        looks: u8,
    },
    /// Somebody else has saved something: the user chooses.
    Conflict(Box<Base>),
    /// The camera shows another view now, for which the changes were not drawn: they cannot be kept.
    OtherView(Box<Base>),
}

/// The edit of one camera's areas.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Editor {
    /// What is learned, with the marks as they are edited.
    areas: Areas,
    base: Base,
    selection: CellSet,
    /// The marks before each step, the last one at the end.
    steps: Vec<Marks>,
    cursor: [u32; 2],
    /// With the pointer, from its press to its release.
    drag: Option<Drag>,
    /// With Shift and the arrow keys. Apart from `drag`: nothing says when it is over, so no pointer may go on with it.
    range: Option<Drag>,
    save: Save,
    /// What came of the last thing the user did.
    note: String,
    has_failed: bool,
}

impl Editor {
    /// Begins with what `mask` tells and, if somebody has suggested one, a `selection`. `None` if it is not known what is
    /// stored.
    #[must_use]
    pub fn new(mask: &MotionMaskDto, selection: CellSet) -> Option<Self> {
        let View::Areas(areas) = View::of(mask) else {
            return None;
        };
        let first = selection.list().first().map(|cell| cell.0);
        Some(Self {
            base: Base::of(mask, &areas)?,
            areas: *areas,
            selection,
            steps: Vec::new(),
            cursor: first.unwrap_or([COLUMNS / 2, ROWS / 2]),
            drag: None,
            range: None,
            save: Save::Idle,
            note: String::new(),
            has_failed: false,
        })
    }

    /// The areas as they will be.
    #[must_use]
    pub const fn areas(&self) -> &Areas {
        &self.areas
    }

    /// The selected squares.
    #[must_use]
    pub const fn selection(&self) -> &CellSet {
        &self.selection
    }

    /// The square in the frame.
    #[must_use]
    pub const fn cursor(&self) -> [u32; 2] {
        self.cursor
    }

    /// Whether something would be lost without a save.
    #[must_use]
    pub fn is_dirty(&self) -> bool {
        *self.areas.marks() != self.base.marks
    }

    /// Whether the user can change something: not while a save is under way or has to be decided on.
    #[must_use]
    pub const fn can_edit(&self) -> bool {
        matches!(self.save, Save::Idle)
    }

    /// Whether the newest state has to be read at once.
    #[must_use]
    pub const fn is_outdated(&self) -> bool {
        matches!(self.save, Save::Outdated)
    }

    /// Whether the save may still come.
    #[must_use]
    pub const fn is_unconfirmed(&self) -> bool {
        matches!(self.save, Save::Unconfirmed { .. })
    }

    /// Whether the save is on its way.
    #[must_use]
    pub const fn is_saving(&self) -> bool {
        matches!(self.save, Save::Saving)
    }

    /// Whether the user has to decide about the newer areas.
    #[must_use]
    pub const fn has_conflict(&self) -> bool {
        matches!(self.save, Save::Conflict(_) | Save::OtherView(_))
    }

    /// Whether the own changes can be put on top of them.
    #[must_use]
    pub const fn can_go_on(&self) -> bool {
        matches!(self.save, Save::Conflict(_))
    }

    // Selecting.

    /// A pointer is pressed on `cell`. A `coarse` one, a finger, only moves the frame there until it is dragged.
    pub fn press(&mut self, cell: [u32; 2], coarse: bool) {
        if !self.can_edit() {
            return;
        }
        let drag = Drag {
            from: cell,
            before: self.selection,
            selects: !self.selection.contains(cell),
        };
        (self.cursor, self.drag, self.range) = (cell, Some(drag), None);
        if !coarse {
            self.selection = drag.to(cell);
        }
    }

    /// The pointer is over `cell` now. Returns whether that changes anything: only between its press and its release.
    pub fn drag_to(&mut self, cell: [u32; 2]) -> bool {
        let Some(drag) = self.drag.filter(|_| cell != self.cursor) else {
            return false;
        };
        (self.cursor, self.selection) = (cell, drag.to(cell));
        true
    }

    /// Whether the pointer is selecting.
    #[must_use]
    pub const fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The pointer is up.
    pub const fn release(&mut self) {
        self.drag = None;
    }

    /// The browser has taken the pointer away: what it has selected so far does not count.
    pub const fn cancel_drag(&mut self) {
        if let Some(drag) = self.drag.take() {
            self.selection = drag.before;
        }
    }

    /// Nothing goes on with a selection any more.
    const fn end_selecting(&mut self) {
        (self.drag, self.range) = (None, None);
    }

    /// Moves the frame by so many squares, to the edge at most. With `selects` all squares from where that began are selected.
    pub fn step(&mut self, [right, down]: [i32; 2], selects: bool) {
        if !self.can_edit() {
            return;
        }
        let [column, row] = self.cursor;
        let to = [
            column.saturating_add_signed(right).min(COLUMNS - 1),
            row.saturating_add_signed(down).min(ROWS - 1),
        ];
        let range = self.range;
        self.end_selecting();
        if selects {
            let range = range.unwrap_or(Drag {
                from: self.cursor,
                before: self.selection,
                selects: true,
            });
            (self.selection, self.range) = (range.to(to), Some(range));
        }
        self.cursor = to;
    }

    /// Selects the square in the frame, or takes that back.
    pub fn toggle(&mut self) {
        self.press(self.cursor, false);
        self.release();
    }

    /// Selects nothing.
    pub fn clear_selection(&mut self) {
        if self.can_edit() {
            self.selection = CellSet::default();
            self.end_selecting();
        }
    }

    // Changing.

    /// Whether there are squares to mark.
    #[must_use]
    pub fn can_mark(&self) -> bool {
        self.can_edit() && !self.selection.is_empty()
    }

    /// Marks the selected squares, or takes their mark away. They are not selected afterwards, so that one sees what they are.
    pub fn mark(&mut self, mark: Option<Mark>) {
        if !self.can_mark() {
            return;
        }
        let (before, count) = (*self.areas.marks(), squares(self.selection.len()));
        let after = before.with(&self.selection, mark);
        (self.selection, self.has_failed) = (CellSet::default(), false);
        self.end_selecting();
        if after == before {
            self.note = format!("{count}: nothing to change.");
            return;
        }
        if self.steps.len() >= MOST_STEPS {
            self.steps.remove(0);
        }
        self.steps.push(before);
        self.areas = self.areas.with_marks(after);
        self.note = format!("{count}: {}. Not saved yet.", tool(mark).done);
    }

    /// Whether there is a step to undo.
    #[must_use]
    pub const fn can_undo(&self) -> bool {
        self.can_edit() && !self.steps.is_empty()
    }

    /// Takes the last step back.
    pub fn undo(&mut self) {
        if !self.can_undo() {
            return;
        }
        if let Some(marks) = self.steps.pop() {
            self.areas = self.areas.with_marks(marks);
            self.has_failed = false;
            self.note = if self.is_dirty() {
                "One step undone. Not saved yet.".to_owned()
            } else {
                "One step undone. The areas are as they were saved.".to_owned()
            };
        }
    }

    // Saving.

    /// Whether there is something to save that the server takes, and nothing under way.
    #[must_use]
    pub fn can_save(&self) -> bool {
        self.can_edit() && self.is_dirty() && self.areas.marks().watched() >= LEAST_WATCHED
    }

    /// What to send; `None` if there is nothing to save. The switch of the filter stays as it was.
    #[must_use]
    pub fn save(&mut self) -> Option<MotionMaskRequest> {
        if !self.can_save() {
            return None;
        }
        (self.save, self.has_failed) = (Save::Saving, false);
        self.end_selecting();
        "Saving\u{2026}".clone_into(&mut self.note);
        let marks = self.areas.marks();
        Some(MotionMaskRequest {
            revision: self.base.revision.clone(),
            read_in_block: self.base.read_in_block,
            filter: self.base.filter,
            added: marks.added.list(),
            removed: marks.removed.list(),
            locked: marks.locked.list(),
            not_watched: marks.not_watched.list(),
        })
    }

    /// The save has failed, or nobody knows. The changes stay.
    pub fn save_failed(&mut self, failure: &CallFailure) {
        let code = failure.code.as_deref();
        match (&failure.error, code) {
            (ApiError::Status(409), _) => {
                self.save = Save::Outdated;
                "Not saved: the areas have changed. Looking for the newest ones\u{2026}"
                    .clone_into(&mut self.note);
            }
            (ApiError::Status(403), Some("forbidden")) => {
                self.refused("only an administrator can change the areas.");
            }
            // The page has a new token by now if the old one was the reason.
            (ApiError::Status(403), _) => {
                self.refused("the server refused the request. Save again.");
            }
            (ApiError::Status(503), Some("unavailable")) => {
                self.refused("the server cannot save just now. Save again in a moment.");
            }
            (
                ApiError::Status(500..)
                | ApiError::Transport(_)
                | ApiError::Decode
                | ApiError::TooLarge,
                _,
            ) => self.wait(),
            // The page can be older than the server, and then it does not know all that a change needs.
            (ApiError::Status(400), _) => {
                self.refused("the server did not accept the change.");
                self.note
                    .push_str(" Reload the page and try again. Reloading loses them.");
            }
            _ => self.refused("the server did not accept the change."),
        }
    }

    fn refused(&mut self, why: &str) {
        (self.save, self.has_failed) = (Save::Idle, true);
        self.note = format!("Not saved: {why} Your changes are still here.");
    }

    fn wait(&mut self) {
        self.save = Save::Unconfirmed { looks: 0 };
        "The server has not said yet whether the changes are saved. They may be. This page keeps looking and tells you."
            .clone_into(&mut self.note);
    }

    /// The page was left and is back. An answer that was still to come did not reach it.
    pub fn resume(&mut self) {
        self.end_selecting();
        if self.is_saving() {
            self.wait();
        } else if self.can_edit() {
            (self.note, self.has_failed) = (
                "Your changes from before are still here. They are not saved yet.".to_owned(),
                false,
            );
        }
    }

    /// The page has read `mask`. Returns whether what was edited is stored now, so that the editing is over.
    #[must_use]
    pub fn see(&mut self, mask: &MotionMaskDto) -> bool {
        let View::Areas(now) = View::of(mask) else {
            return false; // it is not known what is stored, so wait on
        };
        let (marks, is_dirty) = (*self.areas.marks(), self.is_dirty());
        let found = Base::of(mask, &now);
        self.areas = now.with_known_marks(marks);
        let is_waiting = !matches!(self.save, Save::Idle | Save::Saving);
        let Some(found) = found else {
            if self.is_unconfirmed() {
                (self.save, self.has_failed) = (Save::Idle, true);
                "Nobody knows whether your changes are saved: the server cannot read the saved areas now. Its log says why. Your changes are still here."
                    .clone_into(&mut self.note);
            } else if is_waiting {
                self.refused("the server cannot read the saved areas. Its log says why.");
            }
            return false;
        };
        let is_old = found.revision == self.base.revision;
        let (is_unconfirmed, had_conflict) = (self.is_unconfirmed(), self.can_go_on());
        match &mut self.save {
            Save::Saving => return false,
            // Nothing is lost, so there is nothing to decide.
            _ if found.view != self.base.view && !is_dirty => {
                self.take_over(found);
                "This camera shows another view now.".clone_into(&mut self.note);
            }
            // Before all else: nothing that was drawn for one view may get onto another, and equal marks say nothing.
            _ if found.view != self.base.view => {
                (self.save, self.has_failed) = (Save::OtherView(Box::new(found)), false);
                self.end_selecting();
                "This camera shows another view since you began, or was told to learn again. Your changes were drawn for the view before, so they cannot be saved. Load the areas as they are now."
                    .clone_into(&mut self.note);
            }
            Save::Idle => return false,
            _ if found.marks == marks => return true,
            Save::Unconfirmed { looks } if is_old => {
                *looks = looks.saturating_add(1);
                if *looks >= OLD_LOOKS {
                    self.refused("the change had no effect. Save again.");
                }
            }
            _ if is_old => self.refused("the server was not ready. Save again."),
            _ => {
                self.save = Save::Conflict(Box::new(found));
                if had_conflict {
                    return false; // what was said of it still holds
                }
                if is_unconfirmed {
                    "Nobody knows whether your changes were saved: after that, the areas or the switch of the filter were changed somewhere else. What do you want to do?"
                } else {
                    "Not saved: the areas or the switch of the filter have been changed somewhere else since you began. Nothing was overwritten. What do you want to do?"
                }
                .clone_into(&mut self.note);
            }
        }
        false
    }

    /// Begins again with what is stored.
    fn take_over(&mut self, stored: Base) {
        (self.save, self.has_failed) = (Save::Idle, false);
        self.areas = self.areas.with_marks(stored.marks);
        (self.base, self.selection) = (stored, CellSet::default());
        self.end_selecting();
        self.steps.clear();
    }

    /// After a conflict: the newer areas, without the own changes.
    pub fn load_newer(&mut self) {
        let (Save::Conflict(newer) | Save::OtherView(newer)) = &self.save else {
            return;
        };
        let newer = newer.clone();
        self.take_over(*newer);
        "These are the newer areas. Your changes are gone.".clone_into(&mut self.note);
    }

    /// After a conflict: the own changes on top of the newer areas. They still have to be saved.
    pub fn go_on(&mut self) {
        let Save::Conflict(newer) = &self.save else {
            return;
        };
        let newer = newer.clone();
        self.save = Save::Idle;
        let (mine, old) = (*self.areas.marks(), self.base.marks);
        let both = mine.changed(&old).intersection(&newer.marks.changed(&old));
        let both = both.intersection(&mine.changed(&newer.marks)).len();
        let on_top = |marks: &Marks| marks.onto(&old, &newer.marks);
        self.areas = self.areas.with_marks(on_top(&mine));
        for step in &mut self.steps {
            *step = on_top(step);
        }
        self.base = *newer;
        let both = if both == 0 {
            String::new()
        } else {
            format!(" {} changed by both: yours count there.", squares(both))
        };
        self.note = format!(
            "Your changes now lie on top of the newer areas.{both} Look at them, then save again."
        );
    }

    // Words.

    /// What came of the last thing the user did, or how the save goes.
    #[must_use]
    pub fn note(&self) -> &str {
        &self.note
    }

    /// Whether the note is about a failure, for its colour.
    #[must_use]
    pub const fn has_failed(&self) -> bool {
        self.has_failed
    }

    /// The square in the frame and the number of selected ones, for who does not see them.
    #[must_use]
    pub fn place_text(&self) -> String {
        let [column, row] = self.cursor;
        let kind = self.areas.kind_at(self.cursor);
        let kind = kind.map_or("No area", Kind::label);
        let count = match self.selection.len() {
            0 => "Nothing is selected.".to_owned(),
            count => format!("{} selected.", squares(count)),
        };
        let is_selected = if self.selection.contains(self.cursor) {
            ", selected"
        } else {
            ""
        };
        format!(
            "Column {} of {COLUMNS}, row {} of {ROWS}, {}: {kind}{is_selected}. {count}",
            column.saturating_add(1),
            row.saturating_add(1),
            place_of(self.cursor)
        )
    }

    /// What it means that too much of the picture would be ignored or not watched; `None` if it is not so.
    #[must_use]
    pub fn warning(&self) -> Option<String> {
        let warnings = [self.not_watched_warning(), self.too_large_warning()];
        let warnings: Vec<_> = warnings.into_iter().flatten().collect();
        (!warnings.is_empty()).then(|| warnings.join(" "))
    }

    fn not_watched_warning(&self) -> Option<String> {
        let marks = self.areas.marks();
        let watched = marks.watched();
        if watched < LEAST_WATCHED {
            Some(format!(
                "This cannot be saved: only {} would still be watched, and at least {LEAST_WATCHED} must be, a tenth of the picture.",
                squares(watched)
            ))
        } else if marks.is_mostly_not_watched() {
            Some("More than half of the picture would not be watched. Nobody is reported there, people neither. You can save this all the same.".to_owned())
        } else {
            None
        }
    }

    fn too_large_warning(&self) -> Option<String> {
        let when = match self.areas.too_large().as_slice() {
            [] => return None,
            [MaskMode::Day] => "By day",
            [MaskMode::Infrared] => "In infrared, at night,",
            _ => "By day and in infrared",
        };
        Some(format!(
            "Too large: {when} more than a quarter of the picture would be ignored. The filter does not use areas as large as that, because a person could be missed there. Then no event is hidden as usual movement, and squares that are not watched have no effect. Choose smaller areas; you can save these all the same."
        ))
    }
}

/// A way to mark squares.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tool {
    /// The value of the `data-tool` attribute.
    pub name: &'static str,
    /// The button.
    pub label: &'static str,
    /// What follows from it.
    pub meaning: &'static str,
    /// What it has done.
    done: &'static str,
}

/// All of them in the order of the page.
pub const TOOLS: [Option<Mark>; 5] = [
    Some(Mark::NotWatched),
    Some(Mark::Added),
    Some(Mark::Removed),
    Some(Mark::Locked),
    None,
];

/// The words of a mark, or of none.
#[must_use]
pub const fn tool(mark: Option<Mark>) -> Tool {
    match mark {
        Some(Mark::NotWatched) => Tool {
            name: "not_watched",
            label: "Do not watch here",
            meaning: "For a street or other ground that is not yours. Who or what moves only in here is not reported, people neither. Recording goes on. Movement outside is still reported, also while something moves in here, but very faint movement can be missed then. Draw it one square larger than the street: what passes at its edge reaches over it. Leave at least one square between it and a hedge or tree that is ignored, or draw it over the edge of the hedge: a car that touches ignored squares is reported. Light that falls from there onto the rest of the picture is still reported.",
            done: "not watched",
        },
        Some(Mark::Added) => Tool {
            name: "added",
            label: "Ignore swaying here",
            meaning: "Only for things that sway in one place, like plants or cloth. Events with nothing but movement that stays in here are then hidden. This does not hide cars that drive through, or people who walk in or out. In rare cases a person who stays in here is hidden.",
            done: "swaying is ignored here",
        },
        Some(Mark::Removed) => Tool {
            name: "removed",
            label: "Do not ignore, learn again later",
            meaning: "Movement in here is shown again. What was learned here is forgotten. After 14 days of video the filter may learn it again.",
            done: "not ignored any more",
        },
        Some(Mark::Locked) => Tool {
            name: "locked",
            label: "Always watch here",
            meaning: "For a door or a path. Movement in here is never ignored, whatever the filter learns.",
            done: "always watched",
        },
        None => Tool {
            name: "none",
            label: "Leave it to the filter",
            meaning: "Takes your own mark away. Then the filter goes by what it has learned here. Beside an ignored area it is still ignored; to prevent that, choose \"Always watch here\".",
            done: "left to the filter",
        },
    }
}

fn squares(count: u32) -> String {
    match count {
        1 => "1 square".to_owned(),
        count => format!("{count} squares"),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "mask_edit_tests.rs"]
mod tests;
