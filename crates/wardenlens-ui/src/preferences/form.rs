//! The form that edits the preferences: what is typed in it, and what it says about saving. It follows [`Shared`] through
//! [`Form::follow`] and never replaces what the user typed.

use super::{Field, SaveFailure, Shared, number};
use crate::api::types::Preferences;

/// How the form's latest save ended.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
enum Outcome {
    /// Nothing to say: no save yet, or the form was changed after it.
    #[default]
    None,
    Saved,
    /// Saved, but the form was changed while the save was on its way.
    SavedBeforeChange,
    Failed(SaveFailure),
}

/// What the form says about saving.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SaveStatus {
    /// The value of `data-save`: `none`, `saving`, `saved` or `failed`.
    pub attribute: &'static str,
    /// The text.
    pub text: String,
}

/// One input.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Slot {
    text: String,
    /// The user typed the text, and the form has not replaced it since.
    typed: bool,
}

impl Slot {
    /// Whether the text stands for `value`, however it is written (`04` is 4).
    fn holds(&self, value: u32) -> bool {
        number(&self.text) == Some(value)
    }
}

/// The preferences form: what is typed in each field, over the saved values it started from.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Form {
    base: Option<Preferences>,
    slots: [Slot; Field::ALL.len()],
    outcome: Outcome,
    /// A save has started and none has succeeded since, so `base` may not be what the server has: a text that was typed back to
    /// it is still a change.
    unsettled: bool,
    /// The [`Shared`] result this form took last.
    results: u64,
}

impl Form {
    fn fields(&mut self) -> impl Iterator<Item = (Field, &mut Slot)> {
        Field::ALL.into_iter().zip(&mut self.slots)
    }

    /// The text in `field`.
    #[must_use]
    pub fn text(&self, field: Field) -> &str {
        Field::ALL
            .iter()
            .zip(&self.slots)
            .find(|(f, _)| **f == field)
            .map_or("", |(_, slot)| &slot.text)
    }

    /// Brings the form up to date with `shared`; call it after every change of `shared`.
    ///
    /// The result of a save comes before the saved values, so the values that were sent are the form's base by the time it
    /// compares. A form made after a save failed reports the failure and offers what the user had changed; one made after a save
    /// succeeded has nothing to report.
    pub fn follow(&mut self, shared: &Shared) {
        let Some(saved) = shared.saved() else {
            return;
        };
        let new = self.base.is_none();
        if new {
            self.rebase(saved);
        }
        if shared.saving() {
            self.unsettled = true;
            self.outcome = Outcome::None;
        }
        if self.results != shared.results {
            self.results = shared.results;
            if let Some(ended) = &shared.ended
                && !(new && ended.result.is_ok())
            {
                if ended.result.is_err() {
                    self.offer(&ended.sent, ended.before.as_ref());
                }
                self.save_ended(&ended.sent, ended.result);
            }
        }
        self.rebase(saved);
    }

    /// Puts what the user had changed from `before` to `sent` back in the fields that were not typed in since.
    fn offer(&mut self, sent: &Preferences, before: Option<&Preferences>) {
        for (field, slot) in self.fields() {
            let value = field.of(sent);
            if !slot.typed && before.is_some_and(|before| field.of(before) != value) {
                slot.text = value.to_string();
                slot.typed = true;
            }
        }
    }

    /// The saved values are `saved` now. A field the user has not changed follows them; a changed one keeps its text.
    pub fn rebase(&mut self, saved: &Preferences) {
        let base = self.base.replace(saved.clone());
        let unsettled = self.unsettled;
        for (field, slot) in self.fields() {
            let as_saved = !unsettled && base.as_ref().is_some_and(|b| slot.holds(field.of(b)));
            if !slot.typed || as_saved {
                *slot = Slot {
                    text: field.of(saved).to_string(),
                    typed: false,
                };
            }
        }
    }

    /// The user typed `text` in `field`.
    pub fn edit(&mut self, field: Field, text: String) {
        if let Some((_, slot)) = self.fields().find(|(f, _)| *f == field) {
            *slot = Slot { text, typed: true };
        }
        self.outcome = Outcome::None;
    }

    /// What is wrong with `field`, if anything.
    #[must_use]
    pub fn error(&self, field: Field) -> Option<String> {
        let (low, high) = field.range();
        field
            .parse(self.text(field))
            .is_none()
            .then(|| format!("Enter a whole number from {low} to {high}."))
    }

    /// The values to save; `None` while a field is wrong.
    #[must_use]
    pub fn values(&self) -> Option<Preferences> {
        let value = |field: Field| field.parse(self.text(field));
        Some(Preferences {
            grid_max: value(Field::GridMax)?,
            recap_speed: value(Field::RecapSpeed)?,
            recent_motion_minutes: value(Field::RecentMotionMinutes)?,
            tile_min_height: value(Field::TileMinHeight)?,
            tile_min_width: value(Field::TileMinWidth)?,
        })
    }

    /// The save of `sent` ended. What is typed stays as it is; after a success `sent` is what it is compared with.
    pub fn save_ended(&mut self, sent: &Preferences, result: Result<(), SaveFailure>) {
        if let Err(failure) = result {
            self.outcome = Outcome::Failed(failure);
            return;
        }
        self.unsettled = false;
        self.base = Some(sent.clone());
        for (field, slot) in self.fields() {
            if !slot.typed {
                slot.text = field.of(sent).to_string();
            }
        }
        self.outcome = if self.values().as_ref() == Some(sent) {
            Outcome::Saved
        } else {
            Outcome::SavedBeforeChange
        };
    }

    /// What to say about saving; `saving` is [`Shared::saving`].
    #[must_use]
    pub fn status(&self, saving: bool) -> SaveStatus {
        let (attribute, text) = match self.outcome {
            _ if saving => ("saving", "Saving\u{2026}".to_owned()),
            Outcome::None => ("none", String::new()),
            Outcome::Saved => ("saved", "Saved.".to_owned()),
            Outcome::SavedBeforeChange => (
                "saved",
                "Saved, without the changes you made since. Save again to keep them.".to_owned(),
            ),
            Outcome::Failed(SaveFailure::NotStored) => (
                "failed",
                format!("{}{}", SaveFailure::NotStored.text(), self.stored()),
            ),
            Outcome::Failed(failure) => ("failed", failure.text().to_owned()),
        };
        SaveStatus { attribute, text }
    }

    /// The saved values that the fields do not show, as ` Stored now: <label> <value>, ...`; empty when they show them all.
    fn stored(&self) -> String {
        let Some(base) = &self.base else {
            return String::new();
        };
        let differing: Vec<String> = Field::ALL
            .into_iter()
            .zip(&self.slots)
            .filter(|(field, slot)| !slot.holds(field.of(base)))
            .map(|(field, _)| format!("{} {}", field.label(), field.of(base)))
            .collect();
        if differing.is_empty() {
            return String::new();
        }
        format!(" Stored now: {}.", differing.join(", "))
    }
}
