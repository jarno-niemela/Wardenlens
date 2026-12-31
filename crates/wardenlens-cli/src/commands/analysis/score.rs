//! What became of the labelled events, as counts (ADR 0017 section 10).

use std::collections::BTreeMap;

use serde_json::{Map, Value, json};
use wardenlens_core::events::Verdict;
use wardenlens_core::motion::Finding;

use super::event::Unjudged;
use super::labels::Label;
use super::report::{Tally, share};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Fate {
    /// Hidden, for this reason.
    Filtered(&'static str),
    /// Shown, and what was found.
    Shown(&'static str),
    /// There is no verdict. Never counted as filtered.
    Unjudged(&'static str),
}

impl From<Result<Finding, Unjudged>> for Fate {
    fn from(result: Result<Finding, Unjudged>) -> Self {
        match result {
            Ok(found) => match found.verdict() {
                Verdict::Filtered(reason) => Self::Filtered(reason.as_str()),
                _ => Self::Shown(found.as_str()),
            },
            Err(why) => Self::Unjudged(why.as_str()),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Outcome {
    pub(super) id: String,
    /// `None`: the entry has no usable label, or says again what another one says.
    pub(super) label: Option<Label>,
    pub(super) fate: Fate,
    /// The cells of the mask that judged it (see [`Judged`](super::event::Judged)); `None` if none did.
    pub(super) mask_cells: Option<u32>,
}

impl Outcome {
    pub(super) fn json(&self) -> Value {
        let (result, why) = match self.fate {
            Fate::Filtered(why) => ("filtered", why),
            Fate::Shown(why) => ("shown", why),
            Fate::Unjudged(why) => ("unjudged", why),
        };
        let label = self.label.map(Label::as_str);
        json!({
            "event": self.id, "label": label, "result": result, "why": why, "mask_cells": self.mask_cells,
        })
    }
}

#[derive(Debug, Clone, Default)]
struct Row {
    filtered: Tally,
    shown: Tally,
    unjudged: Tally,
    /// Judged with a mask that had learned nothing, so it could not be filtered as usual motion.
    empty: u64,
}

/// Events by label and by what became of them.
#[derive(Debug, Clone, Default)]
pub(super) struct Score(BTreeMap<Option<Label>, Row>);

impl Score {
    pub(super) fn add(&mut self, outcome: &Outcome) {
        let row = self.0.entry(outcome.label).or_default();
        match outcome.fate {
            Fate::Filtered(reason) => row.filtered.count(reason),
            Fate::Shown(found) => row.shown.count(found),
            Fate::Unjudged(why) => row.unjudged.count(why),
        }
        row.empty = row
            .empty
            .saturating_add((outcome.mask_cells == Some(0)).into());
    }

    /// The events with these labels. One without a verdict counts as not filtered.
    fn sum(&self, is_meant: impl Fn(Label) -> bool) -> Value {
        let rows = self.0.iter();
        let rows = rows.filter(|(label, _)| label.is_some_and(&is_meant));
        let (mut filtered, mut left, mut unjudged, mut empty) = (0_u64, 0_u64, 0_u64, 0_u64);
        for (_, row) in rows {
            filtered = filtered.saturating_add(row.filtered.sum());
            left = left.saturating_add(row.shown.sum());
            unjudged = unjudged.saturating_add(row.unjudged.sum());
            empty = empty.saturating_add(row.empty);
        }
        let judged = filtered.saturating_add(left);
        let events = judged.saturating_add(unjudged);
        json!({
            "events": events,
            "filtered": filtered,
            "left": left,
            "unjudged": unjudged,
            "judged_with_empty_mask": empty,
            "filtered_share": share(filtered, events),
            "filtered_share_of_judged": share(filtered, judged),
        })
    }

    pub(super) fn json(&self) -> Value {
        let rows = self.0.iter().map(|(label, row)| {
            let judged = row.filtered.sum().saturating_add(row.shown.sum());
            let value = json!({
                "events": judged.saturating_add(row.unjudged.sum()),
                "filtered": row.filtered.json(),
                "shown": row.shown.json(),
                "unjudged": row.unjudged.json(),
                "judged_with_empty_mask": row.empty,
            });
            (label.map_or("bad_entry", Label::as_str).to_owned(), value)
        });
        json!({
            "by_label": rows.collect::<Map<_, _>>(),
            "real": self.sum(|label| label == Label::Real),
            "false_alarms": self.sum(|label| label != Label::Real),
            "false_alarms_without_light": self.sum(|label| !matches!(label, Label::Real | Label::Light)),
        })
    }
}
