//! Masks that know what they learned from. ADR 0017 section 10: "No event is judged with a mask that saw its slot."

use wardenlens_core::motion::{AreasEdit, Mode, MotionMask, Report};

use super::event::EventTime;
use super::reader::LONGEST_STEP_MS;

/// A mask judges no event that lies closer than this to what it saw. A slot of the mask is 5 minutes of video, so it learned
/// from no slot in which the event could be.
const APART_MS: i64 = 300_000;
/// What is kept from a mask on each side of its events. A little more, so that it may judge them.
const HELD_OUT_MS: i64 = APART_MS + 1000;

/// Stretches of wall clock in which frames were seen: the first and the last instant of each.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct Ranges(pub(super) Vec<(i64, i64)>);

impl Ranges {
    pub(super) fn add(&mut self, at: i64) {
        match self.0.last_mut() {
            Some((_, last)) if (0..=LONGEST_STEP_MS).contains(&at.saturating_sub(*last)) => {
                *last = at;
            }
            _ => self.0.push((at, at)),
        }
    }

    /// How far frames follow each other from `at` on. `None` without any at that time.
    pub(super) fn reach(&self, at: i64) -> Option<i64> {
        let mut ranges = self.0.iter();
        let range = ranges.find(|(first, last)| (*first..=*last).contains(&at));
        range.map(|(_, last)| *last)
    }

    /// The last frame before `at`.
    pub(super) fn last_before(&self, at: i64) -> Option<i64> {
        let lasts = self.0.iter().map(|(_, last)| *last);
        lasts.filter(|last| *last < at).max()
    }

    fn come_near(&self, (from, to): (i64, i64)) -> bool {
        let (from, to) = (from.saturating_sub(APART_MS), to.saturating_add(APART_MS));
        self.0
            .iter()
            .any(|(first, last)| *first <= to && from <= *last)
    }

    fn ms(&self) -> i64 {
        let lengths = self
            .0
            .iter()
            .map(|(first, last)| last.saturating_sub(*first));
        lengths.fold(0, i64::saturating_add)
    }
}

/// A mask and the time it learned from. The mask is private: [`to_judge`](Self::to_judge) is the only way to judge with it.
#[derive(Debug, Clone, Default)]
pub(super) struct Taught {
    mask: MotionMask,
    seen: Ranges,
    /// The user ended the run in which it learned, so it knows less than its files would have taught it.
    pub(super) is_partial: bool,
}

impl Taught {
    pub(super) const fn restored(mask: MotionMask, seen: Ranges) -> Self {
        Self {
            mask,
            seen,
            is_partial: false,
        }
    }

    /// As if the user had just drawn these areas.
    pub(super) fn draw(&mut self, areas: &AreasEdit) {
        self.mask.edit_areas(areas);
    }

    pub(super) fn observe(&mut self, report: &Report<'_>, at: i64) {
        self.seen.add(at);
        // What is new or worth saving is of interest to the service only.
        let _ = self.mask.observe(report);
    }

    /// The mask in its stored form, without areas, if it saw nothing within 5 minutes of what is needed to judge the event.
    pub(super) fn to_judge(&self, event: EventTime) -> Option<Vec<u8>> {
        (!self.seen.come_near(event.needs())).then(|| self.mask.to_bytes())
    }

    /// The mask in its stored form and what it saw, to be kept together.
    pub(super) fn to_keep(&self) -> (Vec<u8>, &Ranges) {
        (self.mask.to_bytes(), &self.seen)
    }

    /// How long it learned, and the cells it filters by day and in infrared.
    pub(super) fn size(&self) -> (i64, [u32; 2]) {
        let cells = [Mode::Day, Mode::Infrared].map(|mode| self.mask.area(mode).len());
        (self.seen.ms(), cells)
    }
}

/// The masks that one pass over the video teaches, each with the time that is kept from it.
pub(super) struct Lessons(Vec<(Option<(i64, i64)>, Taught)>);

impl Lessons {
    /// One mask for each half of the events, which does not see that half. They come in the order of time. `with_all` puts one before them
    /// that sees everything. All learn with `areas`.
    pub(super) fn new(events: &[EventTime], with_all: bool, areas: Option<&AreasEdit>) -> Self {
        let (early, late) = events.split_at(events.len().div_ceil(2));
        let held_out = [early, late].map(|half| {
            let needs = half.iter().map(|event| event.needs());
            let (from, to) = needs.reduce(|a, b| (a.0.min(b.0), a.1.max(b.1)))?;
            Some((
                from.saturating_sub(HELD_OUT_MS),
                to.saturating_add(HELD_OUT_MS),
            ))
        });
        let halves = held_out.into_iter().flatten().map(Some);
        let all = with_all.then_some(None);
        let lessons = all.into_iter().chain(halves);
        let taught = || {
            let mut taught = Taught::default();
            if let Some(areas) = areas {
                taught.draw(areas);
            }
            taught
        };
        Self(lessons.map(|kept| (kept, taught())).collect())
    }

    /// Shows a frame to each mask that may see it. For the others it is a missing report, so their running slot starts again.
    pub(super) fn observe(&mut self, report: &Report<'_>, at: i64) {
        for (held_out, taught) in &mut self.0 {
            if held_out.is_none_or(|(from, to)| !(from..=to).contains(&at)) {
                taught.observe(report, at);
            }
        }
    }

    pub(super) const fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    pub(super) fn into_masks(self) -> Vec<Taught> {
        self.0.into_iter().map(|(_, taught)| taught).collect()
    }
}
