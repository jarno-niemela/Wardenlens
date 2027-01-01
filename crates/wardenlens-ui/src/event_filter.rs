//! The pure half of the page with the false-alarm filter of one camera (task #912, ADR 0017 sections 7 to 9 and 12): what the
//! page says, and what its switch does. `filter_page.rs` fetches and draws.
//!
//! ```text
//!              press                 200
//! no change ----------> on its way ----------> saved
//!                         |  |  '--- refused ------------------> not changed, and why
//!                         |  '------ 409 --> read again -------> asks again, or it is so already
//!                         '--------- no answer --> read again and again --> saved, or no effect
//! ```
//!
//! **The switch always shows what the server said last**, never what the user wants. The words are for people who do not know
//! how the filter works: a cell of the mask is a "square", and nothing is said about how long the learning still takes, because
//! that depends on what will move (ADR 0017 section 12).

use crate::api::client::{ApiError, CallFailure};
use crate::api::types::{MaskState, MotionMaskDto, MotionMaskRequest, NotAnalysed};
use crate::mask_areas::{CellSet, View};
use crate::mask_edit::Editor;
use crate::recent::start_text;

mod words;

pub use words::{
    StateText, also_off, count_facts, not_watched_text, progress_lines, since_text, state_text,
};

/// Element ids of the page that browser tests drive. A rename is a breaking change for those tests.
pub mod hooks {
    /// The page `<section>`. Carries `data-camera-id`.
    pub const PAGE: &str = "filter-page";
    /// What the page cannot show and why: always present, `hidden` while there is nothing to say.
    pub const NOTICE: &str = "filter-notice";
    /// The retry button, present only when trying again can help.
    pub const RETRY: &str = "filter-retry";
    /// What the filter does now. Carries `data-state`, the name of the state or, if nothing is analysed, of the cause.
    pub const STATE: &str = "filter-state";
    /// The switch, a `<button role="switch">`: only for an admin.
    pub const SWITCH: &str = "filter-switch";
    /// How the latest change went: always present for an admin, with `data-change`.
    pub const CHANGE: &str = "filter-change";
    /// The part with the ignored areas over the picture.
    pub const MASK: &str = "filter-mask";
    /// The box of the picture. Carries `data-picture`, what there is of it.
    pub const MASK_BOX: &str = "filter-mask-box";
    /// The areas over the picture, an `<svg>`: only while they are shown.
    pub const MASK_GRID: &str = "filter-mask-grid";
    /// The switch that shows and hides them, a `<button role="switch">`.
    pub const MASK_SWITCH: &str = "filter-mask-switch";
    /// The button that begins the editing of the areas: only for an admin.
    pub const EDIT: &str = "filter-edit";
    /// The squares over the picture while they are edited: takes the pointer and the keys.
    pub const SURFACE: &str = "filter-mask-surface";
    /// The controls of the editing.
    pub const EDITOR: &str = "filter-editor";
    /// The square in the frame and how many are selected, in words.
    pub const PLACE: &str = "filter-editor-place";
    /// What came of the last step or of the save. Carries `data-dirty`, whether something is not saved.
    pub const NOTE: &str = "filter-editor-note";
    /// That too much of the picture would be ignored: always present while editing, `hidden` while it is not so.
    pub const WARNING: &str = "filter-editor-warning";
    /// Takes the last step back.
    pub const UNDO: &str = "filter-editor-undo";
    /// Saves.
    pub const SAVE: &str = "filter-editor-save";
    /// Ends the editing without a save.
    pub const CLOSE: &str = "filter-editor-close";
    /// After a conflict: the newer areas instead of the own changes.
    pub const NEWER: &str = "filter-editor-newer";
    /// After a conflict: the own changes on top of the newer areas.
    pub const GO_ON: &str = "filter-editor-go-on";
    /// The question before changes are lost, a `<dialog>`.
    pub const LEAVE: &str = "filter-leave";
    /// Its answer that loses nothing.
    pub const STAY: &str = "filter-leave-stay";
    /// The other one.
    pub const GO: &str = "filter-leave-go";
    /// How far the learning is.
    pub const PROGRESS: &str = "filter-progress";
    /// The counts of the events.
    pub const COUNTS: &str = "filter-counts";
}

/// The name of the filter: the heading of its page and the text of the links to it.
pub const NAME: &str = "False-alarm filter";

/// The pause before the page looks again while something is under way ([`Page::next`]).
pub const POLL_MS: i32 = 3_000;

/// How long the page waits for an answer. The server answers a change after 5 s at the latest, also if it has no result.
pub const ANSWER_TIMEOUT_MS: i32 = 15_000;

/// The pause before the page asks again for a camera that could not be read.
pub const CAMERA_RETRY_MS: i32 = 10_000;

/// How often the page looks whether its picture is newer than its areas by some minutes.
pub const LOOK_MS: i32 = 30_000;

/// So old the areas may get under a live picture: at dusk the camera changes its mode, and other areas belong to its picture.
const REFRESH_MS: u64 = 180_000;

/// So long the server may take to find out what is saved before the page says what to do.
const LONG_LOADING_MS: i64 = 180_000;

/// After an unanswered change, so many reads must show the old state before the page says that it had no effect. Together they
/// take longer than the 5 s in which the server begins a change or drops it.
const OLD_LOOKS: u8 = 3;

/// Whether a user of `role` gets the switch. The server decides again.
#[must_use]
pub fn may_switch(role: &str) -> bool {
    role == "admin"
}

/// Why the filter could not be read.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ReadFailure {
    /// No camera has the id.
    UnknownCamera,
    /// The camera was changed while the service ran.
    NeedsRestart,
    /// No answer.
    NoConnection,
    /// The server cannot tell for now.
    Unavailable,
    /// Any other answer.
    Unexpected,
}

impl From<&ApiError> for ReadFailure {
    fn from(error: &ApiError) -> Self {
        match error {
            // 400: the text of the address is no id at all.
            ApiError::Status(400 | 404) | ApiError::InvalidPathParam(_) => Self::UnknownCamera,
            ApiError::Status(409) => Self::NeedsRestart,
            ApiError::Transport(_) => Self::NoConnection,
            ApiError::Status(503) => Self::Unavailable,
            _ => Self::Unexpected,
        }
    }
}

impl ReadFailure {
    /// The failure in words.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::UnknownCamera => {
                "There is no camera at this address. The Cameras page lists them all."
            }
            Self::NeedsRestart => {
                "This camera was added, changed or removed while Wardenlens was running. Restart the service on the server; if the camera still exists, its filter is shown then."
            }
            Self::NoConnection => {
                "No connection to the server. Check the network of this device and try again."
            }
            Self::Unavailable => {
                "The server cannot read the filter of this camera just now. Try again in a moment."
            }
            Self::Unexpected => "Could not read the filter of this camera.",
        }
    }

    /// Whether the same can work later. If not, nothing that was read before is true any more.
    #[must_use]
    pub const fn can_retry(self) -> bool {
        !matches!(self, Self::UnknownCamera | Self::NeedsRestart)
    }
}

/// How far a press of the switch has come.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
enum Change {
    #[default]
    None,
    /// On its way.
    Saving(bool),
    /// Refused because the page was not up to date: waits for the newest state.
    Outdated(bool),
    /// It may still come.
    Unconfirmed {
        wanted: bool,
        /// Of the state in which it was pressed.
        revision: Option<String>,
        /// How many reads have shown the old state since.
        looks: u8,
    },
    Saved(bool),
    AlreadySo(bool),
    AskAgain(bool),
    NoEffect,
    Refused(&'static str),
}

/// What the page does next by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Next {
    /// Nothing: what it shows stays until the user does something.
    Nothing,
    /// It reads at once.
    Read,
    /// It reads after [`POLL_MS`].
    ReadLater,
}

/// Names a read. Only the latest one counts, and only if no change was begun or answered since: another could still show the
/// state before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Ticket(u64);

/// Everything the page knows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Page {
    mask: Option<MotionMaskDto>,
    /// When `mask` was read.
    read_at: i64,
    failure: Option<ReadFailure>,
    change: Change,
    /// The switch as it was last known.
    is_on: Option<bool>,
    latest: u64,
    /// The first read of those in a row that said [`MaskState::Loading`].
    loading_since: Option<i64>,
    /// The user has asked to read again and waits.
    is_retrying: bool,
    /// The wait that ended while the page was hidden.
    held: Option<Ticket>,
    /// The edit of the areas that is under way.
    editor: Option<Editor>,
    /// Whether the latest edit ended with a save.
    has_saved_areas: bool,
}

impl Page {
    /// Whether nothing has been answered yet.
    #[must_use]
    pub const fn is_loading(&self) -> bool {
        self.mask.is_none() && self.failure.is_none()
    }

    /// The filter as it was read last.
    #[must_use]
    pub const fn mask(&self) -> Option<&MotionMaskDto> {
        self.mask.as_ref()
    }

    /// Why the last read failed.
    #[must_use]
    pub const fn failure(&self) -> Option<ReadFailure> {
        self.failure
    }

    /// The switch as the server told it last; `None` while it has not.
    #[must_use]
    pub const fn is_on(&self) -> Option<bool> {
        self.is_on
    }

    /// Whether the switch can be pressed.
    #[must_use]
    pub fn can_press(&self) -> bool {
        self.request().is_some()
    }

    /// The edit of the areas that is under way.
    #[must_use]
    pub const fn editor(&self) -> Option<&Editor> {
        self.editor.as_ref()
    }

    /// Whether changes of the areas would be lost if the page went now.
    #[must_use]
    pub fn has_unsaved_areas(&self) -> bool {
        self.editor.as_ref().is_some_and(Editor::is_dirty)
    }

    /// Whether the latest edit of the areas ended with a save.
    #[must_use]
    pub const fn has_saved_areas(&self) -> bool {
        self.has_saved_areas
    }

    fn new_editor(&self, selection: CellSet) -> Option<Editor> {
        // The switch writes the same record, so one of them at a time.
        if self.is_pending() || self.editor.is_some() {
            return None;
        }
        Editor::new(self.mask.as_ref()?, selection)
    }

    /// Whether the areas can be edited now.
    #[must_use]
    pub fn can_edit_areas(&self) -> bool {
        self.new_editor(CellSet::default()).is_some()
    }

    /// The editing begins, with a selection if somebody has suggested one. Nothing happens if it cannot begin now.
    pub fn edit_areas(&mut self, selection: CellSet) {
        if let Some(editor) = self.new_editor(selection) {
            (self.editor, self.has_saved_areas) = (Some(editor), false);
        }
    }

    /// The user does something in the editor.
    pub fn change_areas(&mut self, change: impl FnOnce(&mut Editor)) {
        if let Some(editor) = &mut self.editor {
            change(editor);
        }
    }

    /// The editing ends without a save. Not while one is under way, which could still come.
    pub fn close_editor(&mut self) {
        if self.editor.as_ref().is_some_and(Editor::can_edit) {
            self.editor = None;
        }
    }

    /// Takes the edit out of a page that goes away without having asked, if there is something to lose.
    pub fn keep_editor(&mut self) -> Option<Editor> {
        self.editor.take_if(|editor| editor.is_dirty())
    }

    /// Goes on with the edit of an earlier page.
    pub fn resume_editor(&mut self, mut editor: Editor) {
        editor.resume();
        self.editor = Some(editor);
    }

    /// The user saves the areas. What to send; `None` if there is nothing to save, or it cannot be saved now.
    #[must_use]
    pub fn save_areas(&mut self) -> Option<MotionMaskRequest> {
        let request = self.editor.as_mut()?.save()?;
        let _ = self.ticket(); // a read on its way does not count any more
        self.is_retrying = false;
        Some(request)
    }

    /// The save of the areas has ended, at the time `now_ms`.
    pub fn areas_ended(&mut self, result: Result<MotionMaskDto, CallFailure>, now_ms: i64) {
        let Some(editor) = self.editor.as_mut().filter(|editor| editor.is_saving()) else {
            return;
        };
        match result {
            Ok(mask) => {
                (self.editor, self.has_saved_areas) = (None, true);
                self.show(mask, now_ms);
            }
            Err(failure) if failure.error == ApiError::Status(404) => {
                self.fail(ReadFailure::UnknownCamera);
            }
            Err(failure) => editor.save_failed(&failure),
        }
    }

    /// What the picture shows: the areas as they are edited, or as they were read. And whether they are edited.
    #[must_use]
    pub fn areas(&self) -> Option<(View, MaskState, bool)> {
        let mask = self.mask.as_ref()?;
        let edited = self.editor.as_ref().map(Editor::areas);
        let view = edited.map_or_else(
            || View::of(mask),
            |areas| View::Areas(Box::new(areas.clone())),
        );
        Some((view, mask.state, edited.is_some()))
    }

    fn is_saving(&self) -> bool {
        matches!(self.change, Change::Saving(_))
            || self.editor.as_ref().is_some_and(Editor::is_saving)
    }

    const fn is_pending(&self) -> bool {
        matches!(
            self.change,
            Change::Saving(_) | Change::Outdated(_) | Change::Unconfirmed { .. }
        )
    }

    const fn ticket(&mut self) -> Ticket {
        self.latest = self.latest.wrapping_add(1);
        Ticket(self.latest)
    }

    /// A read begins. Not while a change is on its way, whose answer tells more.
    #[must_use]
    pub fn read_started(&mut self) -> Option<Ticket> {
        if self.is_saving() {
            return None;
        }
        Some(self.ticket())
    }

    /// The user asks to read again. The read itself is begun like any other.
    pub fn retry(&mut self) {
        self.is_retrying = !self.is_saving();
    }

    /// The pause that began with `ticket` is over. Whether to read now: not if something newer has begun, and not while nobody
    /// sees the page. Then [`Page::shown`] makes up for it.
    #[must_use]
    pub fn wait_ended(&mut self, ticket: Ticket, is_visible: bool) -> bool {
        if !self.is_latest(ticket) {
            return false;
        }
        self.held = (!is_visible).then_some(ticket);
        is_visible
    }

    /// The page is seen again. Whether to read now, which is so once if a pause ended meanwhile.
    #[must_use]
    pub fn shown(&mut self) -> bool {
        let reads = self
            .held
            .take()
            .is_some_and(|ticket| self.is_latest(ticket));
        if reads {
            // Nobody looked in between, so a server that is loading now need not have been loading all the time.
            self.loading_since = None;
        }
        reads
    }

    /// Whether to read again when the page is seen again: only if nothing is under way, which goes on by itself.
    #[must_use]
    pub fn may_refresh(&self) -> bool {
        self.mask.is_some() && self.next() == Next::Nothing
    }

    /// Whether what is shown has become too old at `now_ms` for the live picture. Without a picture, or while nobody sees the
    /// page, it may get as old as it likes.
    #[must_use]
    pub fn is_due(&self, now_ms: i64, has_picture: bool, is_visible: bool) -> bool {
        // Either way: the clock of the device may have been set back.
        has_picture
            && is_visible
            && self.may_refresh()
            && now_ms.abs_diff(self.read_at) >= REFRESH_MS
    }

    /// When what is shown was read.
    #[must_use]
    pub const fn read_at(&self) -> i64 {
        self.read_at
    }

    /// Whether nothing newer has begun since `ticket`.
    #[must_use]
    pub fn is_latest(&self, ticket: Ticket) -> bool {
        ticket == Ticket(self.latest)
    }

    /// The read of `ticket` has ended, at the time `now_ms`. Returns whether it counted. **If not, nothing may follow from it**:
    /// what has overtaken it goes on. Else two reads could overtake each other for ever.
    pub fn read_ended(
        &mut self,
        ticket: Ticket,
        result: Result<MotionMaskDto, ReadFailure>,
        now_ms: i64,
    ) -> bool {
        if !self.is_latest(ticket) {
            return false;
        }
        self.is_retrying = false;
        match result {
            Ok(mask) => {
                self.change = std::mem::take(&mut self.change).after_read(&mask, self.is_on);
                self.show(mask, now_ms);
            }
            Err(failure) => self.fail(failure),
        }
        true
    }

    fn show(&mut self, mask: MotionMaskDto, now_ms: i64) {
        self.failure = None;
        self.is_on = mask.filter.or(self.is_on);
        self.loading_since =
            (mask.state == MaskState::Loading).then(|| self.loading_since.unwrap_or(now_ms));
        if self.editor.as_mut().is_some_and(|editor| editor.see(&mask)) {
            (self.editor, self.has_saved_areas) = (None, true);
        }
        self.mask = Some(mask);
        self.read_at = now_ms;
    }

    fn fail(&mut self, failure: ReadFailure) {
        self.failure = Some(failure);
        self.loading_since = None; // nobody knows what the server did meanwhile
        if !failure.can_retry() {
            (self.mask, self.is_on, self.change) = (None, None, Change::None);
            // They are of a view of the camera that is gone.
            self.editor = None;
        }
    }

    /// The other position of the switch, with everything else as it was read; `None` while that cannot be asked for.
    fn request(&self) -> Option<MotionMaskRequest> {
        // The editor saves the switch with the areas: it would overwrite this change, or be refused because of it.
        if self.is_pending() || self.editor.is_some() {
            return None;
        }
        let mask = self.mask.as_ref()?;
        Some(MotionMaskRequest {
            revision: mask.revision.clone()?,
            read_in_block: mask.read_in_block?,
            filter: !mask.filter?,
            added: mask.added.clone()?,
            removed: mask.removed.clone()?,
            locked: mask.locked.clone()?,
            not_watched: mask.not_watched.clone()?,
        })
    }

    /// The user presses the switch. What to send; `None` if it cannot be pressed now.
    #[must_use]
    pub fn press(&mut self) -> Option<MotionMaskRequest> {
        let request = self.request()?;
        let _ = self.ticket(); // a read on its way does not count any more
        self.is_retrying = false;
        self.change = Change::Saving(request.filter);
        Some(request)
    }

    /// The change that was on its way has ended, at the time `now_ms`.
    pub fn press_ended(&mut self, result: Result<MotionMaskDto, CallFailure>, now_ms: i64) {
        let Change::Saving(wanted) = self.change else {
            return;
        };
        match result {
            Ok(mask) => {
                self.change = Change::Saved(wanted);
                self.is_on = Some(wanted);
                self.show(mask, now_ms);
            }
            Err(failure) if failure.error == ApiError::Status(404) => {
                self.fail(ReadFailure::UnknownCamera);
            }
            Err(failure) => {
                let revision = self.mask.as_ref().and_then(|mask| mask.revision.clone());
                self.change = Change::after_failure(wanted, revision, &failure);
            }
        }
    }

    /// What the page does next.
    #[must_use]
    pub fn next(&self) -> Next {
        let Some(mask) = &self.mask else {
            return Next::Nothing;
        };
        let is_under_way =
            mask.state == MaskState::Loading || mask.cause == Some(NotAnalysed::WarmingUp);
        let editor = self.editor.as_ref();
        // After a read that failed it waits like the others.
        let can_read = self.failure.is_none() && mask.state != MaskState::Loading;
        match self.change {
            _ if self.is_saving() => Next::Nothing,
            Change::Outdated(_) if can_read => Next::Read,
            _ if can_read && editor.is_some_and(Editor::is_outdated) => Next::Read,
            _ if editor.is_some_and(|e| e.is_outdated() || e.is_unconfirmed()) => Next::ReadLater,
            Change::Outdated(_) | Change::Unconfirmed { .. } => Next::ReadLater,
            _ if is_under_way => Next::ReadLater,
            _ => Next::Nothing,
        }
    }

    /// The value of the `data-change` attribute.
    #[must_use]
    pub const fn change_name(&self) -> &'static str {
        match self.change {
            Change::None => "none",
            Change::Saving(_) => "saving",
            Change::Outdated(_) => "outdated",
            Change::Unconfirmed { .. } => "unconfirmed",
            Change::Saved(_) => "saved",
            Change::AlreadySo(_) => "already-so",
            Change::AskAgain(_) => "ask-again",
            Change::NoEffect => "no-effect",
            Change::Refused(_) => "refused",
        }
    }

    /// Whether the change has failed, for the colour of its text.
    #[must_use]
    pub const fn has_failed(&self) -> bool {
        matches!(self.change, Change::NoEffect | Change::Refused(_))
    }

    /// How the latest change went, in words; empty when there is nothing to say.
    #[must_use]
    pub const fn change_text(&self) -> &'static str {
        match self.change {
            Change::None => "",
            Change::Saving(true) => "Switching on\u{2026}",
            Change::Saving(false) => "Switching off\u{2026}",
            Change::Outdated(_) => {
                "Not changed: this page was not up to date. Looking for the newest state\u{2026}"
            }
            Change::Unconfirmed { .. } => {
                "The server has not said yet whether the change is saved. It may still come. This page keeps looking and tells you."
            }
            Change::Saved(true) => "Saved: the filter is on.",
            Change::Saved(false) => "Saved: the filter is off.",
            Change::AlreadySo(true) => "The filter was switched on in the meantime.",
            Change::AlreadySo(false) => "The filter was switched off in the meantime.",
            Change::AskAgain(true) => {
                "Not changed: this page was not up to date. It is now. Do you still want to switch the filter on? Then use the switch again."
            }
            Change::AskAgain(false) => {
                "Not changed: this page was not up to date. It is now. Do you still want to switch the filter off? Then use the switch again."
            }
            Change::NoEffect => {
                "The change had no effect. Use the switch again if you still want it."
            }
            Change::Refused(why) => why,
        }
    }

    /// Why the page shows nothing or something old, or that it reads; empty when there is nothing to say.
    #[must_use]
    pub const fn notice(&self) -> &'static str {
        match self.failure {
            Some(failure) if !self.is_retrying => failure.text(),
            None if !self.is_loading() => "",
            _ => "Loading\u{2026}",
        }
    }

    /// Whether the notice is about a failure.
    #[must_use]
    pub const fn is_failure_told(&self) -> bool {
        self.failure.is_some() && !self.is_retrying
    }

    /// What to do when the server does not find out what is saved.
    #[must_use]
    pub fn long_loading(&self) -> Option<&'static str> {
        let since = self.loading_since?;
        (self.read_at.saturating_sub(since) >= LONG_LOADING_MS).then_some(
            "This has gone on for some minutes. Look at the log of the service: the disk may be full or very slow. If it stays, restart the service.",
        )
    }

    /// When what is shown was read, and what brings something newer.
    #[must_use]
    pub fn as_of(&self, has_picture: bool) -> String {
        let time = start_text(self.read_at);
        let how = match self.next() {
            Next::Nothing if has_picture => {
                "This page looks again every few minutes while it shows the live picture."
            }
            Next::Nothing => "Reload the page to update.",
            Next::Read | Next::ReadLater => "This page updates by itself.",
        };
        format!("As of {time}. {how}")
    }
}

impl Change {
    /// The server has answered a change with a failure, or not at all.
    fn after_failure(wanted: bool, revision: Option<String>, failure: &CallFailure) -> Self {
        let code = failure.code.as_deref();
        match (&failure.error, code) {
            (ApiError::Status(409), _) => Self::Outdated(wanted),
            (ApiError::Status(403), Some("forbidden")) => {
                Self::Refused("Not changed: only an administrator can switch the filter.")
            }
            // The page has a new token by now if the old one was the reason.
            (ApiError::Status(403), _) => {
                Self::Refused("Not changed: the server refused the request. Try again.")
            }
            (ApiError::Status(503), Some("unavailable")) => Self::Refused(
                "Not changed: the server cannot save it just now. Try again in a moment.",
            ),
            (
                ApiError::Status(500..)
                | ApiError::Transport(_)
                | ApiError::Decode
                | ApiError::TooLarge,
                _,
            ) => Self::Unconfirmed {
                wanted,
                revision,
                looks: 0,
            },
            // The page can be older than the server, and then it does not know all that a change needs.
            (ApiError::Status(400), _) => Self::Refused(
                "Not changed: the server did not accept the change. Reload the page and try again.",
            ),
            _ => Self::Refused("Not changed: the server did not accept the change."),
        }
    }

    /// The page has read `mask`; the switch was `was_on` before.
    fn after_read(self, mask: &MotionMaskDto, was_on: Option<bool>) -> Self {
        let is_loading = mask.state == MaskState::Loading;
        match (self, mask.filter) {
            (pending @ (Self::Outdated(_) | Self::Unconfirmed { .. }), None) if is_loading => {
                pending
            }
            // What is stored cannot be read, so there is nothing to ask for either.
            (Self::Outdated(_) | Self::Unconfirmed { .. }, None) => Self::NoEffect,
            (Self::Outdated(wanted), Some(is_on)) if is_on == wanted => Self::AlreadySo(wanted),
            (Self::Outdated(wanted), Some(_)) => Self::AskAgain(wanted),
            (Self::Unconfirmed { wanted, .. }, Some(is_on)) if is_on == wanted => {
                Self::Saved(wanted)
            }
            (
                Self::Unconfirmed {
                    wanted,
                    revision,
                    looks,
                },
                Some(_),
            ) => {
                let looks = looks.saturating_add(1);
                if looks >= OLD_LOOKS || revision != mask.revision {
                    Self::NoEffect
                } else {
                    Self::Unconfirmed {
                        wanted,
                        revision,
                        looks,
                    }
                }
            }
            // It speaks of a position that the switch has left.
            (_, Some(is_on)) if was_on.is_some_and(|was_on| was_on != is_on) => Self::None,
            (other, _) => other,
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "event_filter_tests.rs"]
mod tests;
