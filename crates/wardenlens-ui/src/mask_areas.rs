//! The areas of the motion mask as the filter page shows them (task #832, ADR 0017 section 4): which cells are of which kind,
//! which of them are ignored, and the words for that. Where they lie on the picture is in [`crate::mask_picture`].
//!
//! ```text
//! ignored = grow((learned - not watched) + added) - removed - locked - not watched     grow: with the 8 neighbours
//! ```
//!
//! A cell is shown as one kind: the mark of the user first, then learned, then "around", the neighbours that are ignored too.

use crate::api::types::{Cell, MaskMode, MaskState, MotionMaskDto};
use crate::recent::start_text;

/// The width of the grid in cells.
pub const COLUMNS: u32 = 32;
/// Its height.
pub const ROWS: u32 = 24;
const ROW_COUNT: usize = 24;
/// Above this nothing is ignored (ADR 0017 section 5): a quarter of the picture.
const MOST_IGNORED: u32 = 192;

/// So many squares must stay watched: a tenth of the picture (ADR 0017 section 4). The server refuses less.
pub const LEAST_WATCHED: u32 = 77;
/// Above this more than half of the picture is not watched, and the page warns.
const HALF: u32 = 384;

/// A set of cells: a bit for each column of each row.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CellSet([u32; ROW_COUNT]);

/// Neighbouring cells of one row.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Run {
    /// The row.
    pub row: u32,
    /// The first column.
    pub from: u32,
    /// The column after the last one.
    pub to: u32,
}

impl CellSet {
    /// These cells; `None` if one lies outside the grid.
    #[must_use]
    pub fn of(cells: &[Cell]) -> Option<Self> {
        let mut set = Self::default();
        for &Cell([column, row]) in cells {
            let row = set.0.get_mut(usize::try_from(row).ok()?)?;
            *row |= 1_u32.checked_shl(column)?;
        }
        Some(set)
    }

    fn with(&self, other: &Self, of_rows: impl Fn(u32, u32) -> u32) -> Self {
        let mut rows = self.0;
        for (row, other) in rows.iter_mut().zip(other.0) {
            *row = of_rows(*row, other);
        }
        Self(rows)
    }

    /// The cells of either set.
    #[must_use]
    pub fn union(&self, other: &Self) -> Self {
        self.with(other, |a, b| a | b)
    }

    /// The cells that are not in `other`.
    #[must_use]
    pub fn difference(&self, other: &Self) -> Self {
        self.with(other, |a, b| a & !b)
    }

    /// The cells of both sets.
    #[must_use]
    pub fn intersection(&self, other: &Self) -> Self {
        self.with(other, |a, b| a & b)
    }

    /// The cells of the rectangle with these two corners.
    #[must_use]
    pub fn rectangle([from, top]: [u32; 2], [to, bottom]: [u32; 2]) -> Self {
        let (columns, rows) = (
            from.min(to)..=from.max(to),
            top.min(bottom)..=top.max(bottom),
        );
        let cells = rows.flat_map(|row| columns.clone().map(move |column| Cell([column, row])));
        // None lies outside: what does is left out.
        let inside = cells.filter(|Cell([column, row])| *column < COLUMNS && *row < ROWS);
        Self::of(&inside.collect::<Vec<_>>()).unwrap_or_default()
    }

    /// Whether the cell is one of them.
    #[must_use]
    pub fn contains(&self, [column, row]: [u32; 2]) -> bool {
        let row = usize::try_from(row).ok().and_then(|row| self.0.get(row));
        row.is_some_and(|bits| bits.checked_shr(column).unwrap_or(0) & 1 == 1)
    }

    /// As the server lists them.
    #[must_use]
    pub fn list(&self) -> Vec<Cell> {
        self.cells().map(Cell).collect()
    }

    /// The cells and their neighbours, also the diagonal ones, inside the picture.
    #[must_use]
    pub fn grown(&self) -> Self {
        let mut wide = self.0;
        for row in &mut wide {
            *row |= (*row << 1) | (*row >> 1);
        }
        let (mut above, mut below) = (Self::default(), Self::default());
        for (to, from) in above.0.iter_mut().zip(wide.iter().skip(1)) {
            *to = *from;
        }
        for (to, from) in below.0.iter_mut().skip(1).zip(wide) {
            *to = from;
        }
        Self(wide).union(&above).union(&below)
    }

    /// How many there are.
    #[must_use]
    pub fn len(&self) -> u32 {
        self.0.iter().map(|row| row.count_ones()).sum()
    }

    /// Whether there are none.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    fn cells(&self) -> impl Iterator<Item = [u32; 2]> {
        (0..).zip(self.0).flat_map(|(row, bits)| {
            (0..COLUMNS)
                .filter(move |column| (bits >> column) & 1 == 1)
                .map(move |column| [column, row])
        })
    }

    /// All cells as runs, row by row.
    #[must_use]
    pub fn runs(&self) -> Vec<Run> {
        let mut runs: Vec<Run> = Vec::new();
        for [column, row] in self.cells() {
            let end = column.saturating_add(1);
            match runs.last_mut() {
                Some(run) if run.row == row && run.to == column => run.to = end,
                _ => runs.push(Run {
                    row,
                    from: column,
                    to: end,
                }),
            }
        }
        runs
    }
}

/// What a user can say about a cell, for both modes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mark {
    /// Ignored at once.
    Added,
    /// What was learned is forgotten, and nothing is learned for 14 days of video.
    Removed,
    /// Never ignored.
    Locked,
    /// Nobody is reported there.
    NotWatched,
}

/// All that users have said about the cells. A cell has one mark at most.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Marks {
    /// The cells of [`Mark::Added`].
    pub added: CellSet,
    /// Those of [`Mark::Removed`].
    pub removed: CellSet,
    /// Those of [`Mark::Locked`].
    pub locked: CellSet,
    /// Those of [`Mark::NotWatched`].
    pub not_watched: CellSet,
}

impl Marks {
    /// Those that the server tells; `None` if a cell lies outside the grid. A list that it does not tell is empty.
    fn of(mask: &MotionMaskDto) -> Option<Self> {
        let set = |cells: &Option<Vec<Cell>>| CellSet::of(cells.as_deref().unwrap_or_default());
        Some(Self {
            added: set(&mask.added)?,
            removed: set(&mask.removed)?,
            locked: set(&mask.locked)?,
            not_watched: set(&mask.not_watched)?,
        })
    }

    /// Mark by mark with those of `other`. Everything that goes through all marks is made of this and of [`any`](Self::any).
    fn zip(&self, other: &Self, of: impl Fn(&CellSet, &CellSet) -> CellSet) -> Self {
        Self {
            added: of(&self.added, &other.added),
            removed: of(&self.removed, &other.removed),
            locked: of(&self.locked, &other.locked),
            not_watched: of(&self.not_watched, &other.not_watched),
        }
    }

    fn map(&self, of: impl Fn(&CellSet) -> CellSet) -> Self {
        self.zip(self, |set, _| of(set))
    }

    /// The cells with any mark.
    fn any(&self) -> CellSet {
        let Self {
            added,
            removed,
            locked,
            not_watched,
        } = self;
        added.union(removed).union(locked).union(not_watched)
    }

    /// With `cells` marked like this, or not at all.
    #[must_use]
    pub fn with(&self, cells: &CellSet, mark: Option<Mark>) -> Self {
        let mut marks = self.map(|set| set.difference(cells));
        let set = match mark {
            None => return marks,
            Some(Mark::Added) => &mut marks.added,
            Some(Mark::Removed) => &mut marks.removed,
            Some(Mark::Locked) => &mut marks.locked,
            Some(Mark::NotWatched) => &mut marks.not_watched,
        };
        *set = set.union(cells);
        marks
    }

    /// How many squares are watched.
    #[must_use]
    pub fn watched(&self) -> u32 {
        COLUMNS
            .saturating_mul(ROWS)
            .saturating_sub(self.not_watched.len())
    }

    /// Whether more than half of the picture is not watched.
    #[must_use]
    pub fn is_mostly_not_watched(&self) -> bool {
        self.not_watched.len() > HALF
    }

    /// The cells with another mark than in `other`.
    #[must_use]
    pub fn changed(&self, other: &Self) -> CellSet {
        self.zip(other, |a, b| a.difference(b).union(&b.difference(a)))
            .any()
    }

    /// `newer` with what was changed here since `base`.
    #[must_use]
    pub fn onto(&self, base: &Self, newer: &Self) -> Self {
        let mine = self.changed(base);
        self.zip(newer, |own, theirs| {
            own.intersection(&mine).union(&theirs.difference(&mine))
        })
    }
}

/// What a cell is shown as.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    /// Movement is usual there.
    Learned,
    /// Beside one that is learned or added.
    Around,
    /// The user wants it ignored.
    Added,
    /// The user wants it learned anew.
    Removed,
    /// The user wants it never ignored.
    Locked,
    /// The user wants nobody reported there.
    NotWatched,
}

impl Kind {
    /// In the order of the legend.
    pub const ALL: [Self; 6] = [
        Self::NotWatched,
        Self::Learned,
        Self::Around,
        Self::Added,
        Self::Removed,
        Self::Locked,
    ];

    /// The value of the `data-kind` attribute, and the end of the id of its pattern.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Learned => "learned",
            Self::Around => "around",
            Self::Added => "added",
            Self::Removed => "removed",
            Self::Locked => "locked",
            Self::NotWatched => "not_watched",
        }
    }

    /// Its name in the legend.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Learned => "Learned",
            Self::Around => "Around them",
            Self::Added => "Added",
            Self::Removed => "Removed",
            Self::Locked => "Locked",
            Self::NotWatched => "Not watched",
        }
    }

    /// What it means.
    #[must_use]
    pub const fn meaning(self) -> &'static str {
        match self {
            Self::Learned => "Movement is usual here.",
            Self::Around => {
                "Belongs to the ignored areas too, since things move a little further at times."
            }
            Self::Added => "An administrator wants swaying things ignored here.",
            Self::Removed => {
                "Not ignored. What was learned here is forgotten, and nothing is learned here for 14 days of video."
            }
            Self::Locked => "Never ignored, whatever is learned.",
            Self::NotWatched => {
                "Who moves only in here is not reported, people neither. Recording goes on."
            }
        }
    }
}

/// All that is known of the mask of a camera.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Areas {
    mode: Option<MaskMode>,
    by_day: CellSet,
    in_infrared: CellSet,
    marks: Marks,
    /// Whether the server could read the marks; if not, there are none above.
    are_marks_known: bool,
}

/// What the page can show of a mask.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum View {
    /// The server does not know what is stored.
    NotKnown,
    /// The server speaks of another grid than this page.
    CannotBeShown,
    /// These.
    Areas(Box<Areas>),
}

impl View {
    /// What can be shown of `mask`.
    #[must_use]
    pub fn of(mask: &MotionMaskDto) -> Self {
        if mask.state == MaskState::Loading {
            return Self::NotKnown;
        }
        Areas::of(mask).map_or(Self::CannotBeShown, |areas| Self::Areas(Box::new(areas)))
    }

    /// Why there are no areas to show; empty if there are.
    #[must_use]
    pub const fn text(&self) -> &'static str {
        match self {
            Self::NotKnown => {
                "The server is still finding out which areas are saved for this camera."
            }
            Self::CannotBeShown => {
                "The areas cannot be shown: this page does not understand what the server says about them. Reload the page. If that does not help, the page and the server do not belong together."
            }
            Self::Areas(_) => "",
        }
    }
}

impl Areas {
    fn of(mask: &MotionMaskDto) -> Option<Self> {
        if [mask.columns, mask.rows] != [COLUMNS, ROWS] {
            return None;
        }
        let learned = |areas: &[crate::api::types::LearnedAreaDto]| {
            areas.iter().try_fold(CellSet::default(), |all, area| {
                Some(all.union(&CellSet::of(&area.cells)?))
            })
        };
        Some(Self {
            mode: mask.mode,
            by_day: learned(&mask.learned.day)?,
            in_infrared: learned(&mask.learned.infrared)?,
            marks: Marks::of(mask)?,
            are_marks_known: mask.state != MaskState::AreasUnreadable,
        })
    }

    /// What users have said.
    #[must_use]
    pub const fn marks(&self) -> &Marks {
        &self.marks
    }

    /// The same with other marks.
    #[must_use]
    pub fn with_marks(&self, marks: Marks) -> Self {
        Self {
            marks,
            ..self.clone()
        }
    }

    /// The same with marks that are known, whatever the server could read.
    #[must_use]
    pub fn with_known_marks(&self, marks: Marks) -> Self {
        Self {
            are_marks_known: true,
            ..self.with_marks(marks)
        }
    }

    /// The modes in which too much is ignored, so that the filter does not use it.
    #[must_use]
    pub fn too_large(&self) -> Vec<MaskMode> {
        let mut modes = vec![MaskMode::Day, MaskMode::Infrared];
        modes.retain(|mode| self.ignored(*mode).len() > MOST_IGNORED);
        modes
    }

    /// What the cell is shown as, if it is of any kind.
    #[must_use]
    pub fn kind_at(&self, cell: [u32; 2]) -> Option<Kind> {
        let mut kinds = Kind::ALL.into_iter();
        kinds.find(|kind| self.cells(*kind).contains(cell))
    }

    /// The mode whose learned cells are shown: the one in use, or the day before the first picture.
    #[must_use]
    pub fn mode(&self) -> MaskMode {
        self.mode.unwrap_or(MaskMode::Day)
    }

    const fn learned(&self, mode: MaskMode) -> CellSet {
        match mode {
            MaskMode::Day => self.by_day,
            MaskMode::Infrared => self.in_infrared,
        }
    }

    /// The cells in which usual movement is ignored in this mode, if the filter works.
    #[must_use]
    pub fn ignored(&self, mode: MaskMode) -> CellSet {
        let learned = self.learned(mode).difference(&self.marks.not_watched);
        let grown = learned.union(&self.marks.added).grown();
        grown
            .difference(&self.marks.removed)
            .difference(&self.marks.locked)
            .difference(&self.marks.not_watched)
    }

    /// The cells that are shown as `kind`. Each cell is of one kind at most.
    #[must_use]
    pub fn cells(&self, kind: Kind) -> CellSet {
        let Marks {
            added,
            removed,
            locked,
            not_watched,
        } = self.marks;
        let marked = self.marks.any();
        let learned = self.learned(self.mode()).difference(&marked);
        match kind {
            Kind::Learned => learned,
            Kind::Around => {
                let ignored = self.ignored(self.mode());
                ignored.difference(&marked).difference(&learned)
            }
            Kind::Added => added,
            Kind::Removed => removed,
            Kind::Locked => locked,
            Kind::NotWatched => not_watched,
        }
    }

    /// The legend and the areas in words. What is not known, or is so in the other mode only, is never said to be nothing.
    #[must_use]
    pub fn words(&self) -> Words {
        let sets = [self.by_day, self.in_infrared, self.marks.any()];
        if self.are_marks_known && sets.iter().all(CellSet::is_empty) {
            return Words {
                empty: "There are no areas yet: nothing is learned, and none was set by hand.",
                ..Words::default()
            };
        }
        let legend = Kind::ALL
            .into_iter()
            .filter_map(|kind| Some((kind, self.line(kind)?)));
        let legend: Vec<_> = legend.collect();
        let empty = match self.mode() {
            _ if !legend.is_empty() => "",
            MaskMode::Day => "Nothing is learned by day yet.",
            MaskMode::Infrared => "Nothing is learned in infrared yet.",
        };
        let summary = [MaskMode::Day, MaskMode::Infrared].map(|mode| self.summary(mode));
        Words {
            empty,
            legend,
            summary: summary.into(),
        }
    }

    /// How large the ignored part is in `mode`, and where: what the picture shows, for who does not see it.
    fn summary(&self, mode: MaskMode) -> String {
        let (name, ignored) = (mode_name(mode), self.ignored(mode));
        let size = || {
            format!(
                "{} of the picture, {}.",
                share(ignored.len()),
                place(&ignored)
            )
        };
        match (self.are_marks_known, ignored.is_empty()) {
            (true, true) => format!("{name}: no ignored areas."),
            (true, false) if ignored.len() > MOST_IGNORED => format!(
                "{name}: the ignored areas cover {} That is more than a quarter, so nothing is hidden as usual movement.",
                size()
            ),
            (true, false) => format!("{name}: the ignored areas cover {}", size()),
            (false, true) => format!("{name}: nothing is learned yet."),
            (false, false) => {
                format!(
                    "{name}: what is learned covers, with what lies around it, {}",
                    size()
                )
            }
        }
    }

    /// Which learned cells the picture shows, as it was at `read_at`: the camera may have changed since.
    #[must_use]
    pub fn mode_text(&self, read_at: i64) -> String {
        let time = start_text(read_at);
        match self.mode {
            None => format!(
                "At {time} the camera had not sent a picture to the filter yet. What is learned by day is shown."
            ),
            Some(MaskMode::Day) => {
                format!("At {time} the camera filmed by day, so what is learned by day is shown.")
            }
            Some(MaskMode::Infrared) => format!(
                "At {time} the camera filmed in infrared, so what is learned in infrared is shown."
            ),
        }
    }

    /// The count and the place of the cells of `kind`; `None` if there are none.
    #[must_use]
    pub fn line(&self, kind: Kind) -> Option<String> {
        let cells = self.cells(kind);
        let squares = match cells.len() {
            0 => return None,
            1 => "1 square".to_owned(),
            count => format!("{count} squares"),
        };
        Some(format!("{squares}, {}", place(&cells)))
    }
}

/// What the page says about the areas themselves.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Words {
    /// Instead of the legend, if that has no line.
    pub empty: &'static str,
    /// The kinds that the picture shows, each with its count and place.
    pub legend: Vec<(Kind, String)>,
    /// The ignored part in each mode. Empty if there are no areas at all; then the mode does not matter either.
    pub summary: Vec<String>,
}

/// Whether what is shown is used now, and if not, why.
#[must_use]
pub const fn use_text(state: MaskState) -> &'static str {
    match state {
        MaskState::Loading => "",
        MaskState::AreasUnreadable => {
            "Not used now. The server cannot read the areas that were set by hand, so only what is learned is shown."
        }
        MaskState::NotAnalysed => {
            "Not used now, because the video is not being checked. \"What it does now\" says why."
        }
        MaskState::Off => "Not used now, because the filter is switched off.",
        MaskState::TooLarge => {
            "Not used now, because the ignored areas cover more than a quarter of the picture."
        }
        MaskState::Learning => "Nothing is ignored at the moment.",
        MaskState::Active => {
            "Used now: usual movement that stays inside the ignored areas is hidden."
        }
    }
}

const fn mode_name(mode: MaskMode) -> &'static str {
    match mode {
        MaskMode::Day => "By day",
        MaskMode::Infrared => "In infrared, at night",
    }
}

/// `count` cells as a share of the picture.
fn share(count: u32) -> String {
    let all = COLUMNS.saturating_mul(ROWS);
    let percent = count
        .saturating_mul(100)
        .saturating_add(all / 2)
        .checked_div(all)
        .unwrap_or_default();
    if percent == 0 {
        "less than 1 %".to_owned()
    } else {
        format!("about {percent} %")
    }
}

/// The nine parts of the picture, row by row.
const PARTS: [&str; 9] = [
    "at the top left",
    "at the top",
    "at the top right",
    "on the left",
    "in the middle",
    "on the right",
    "at the bottom left",
    "at the bottom",
    "at the bottom right",
];

/// The part of the picture in which the cell lies.
fn part_of([column, row]: [u32; 2]) -> usize {
    let third = |at: u32, count: u32| at.saturating_mul(3).checked_div(count).unwrap_or(0);
    let part = third(row, ROWS)
        .saturating_mul(3)
        .saturating_add(third(column, COLUMNS));
    usize::try_from(part).unwrap_or(usize::MAX)
}

/// Where the cell is, in words.
#[must_use]
pub fn place_of(cell: [u32; 2]) -> &'static str {
    PARTS.get(part_of(cell)).copied().unwrap_or_default()
}

/// Roughly where the cells are: up to three parts that hold at least four fifths of them or, with "mostly", over half; else
/// that they are in many places.
fn place(cells: &CellSet) -> String {
    let mut parts: Vec<(u32, &str)> = PARTS.iter().map(|name| (0, *name)).collect();
    for cell in cells.cells() {
        if let Some((count, _)) = parts.get_mut(part_of(cell)) {
            *count = count.saturating_add(1);
        }
    }
    // Stable: parts with as many cells stay in the order in which one reads.
    parts.sort_by_key(|(count, _)| std::cmp::Reverse(*count));
    let mut left = cells.len();
    let mut named = Vec::new();
    for (count, name) in parts {
        // The rest is a fifth at most, or the list gets too long.
        if left.saturating_mul(5) <= cells.len() || named.len() == 3 {
            break;
        }
        left = left.saturating_sub(count);
        named.push(name);
    }
    if left.saturating_mul(2) >= cells.len() && !named.is_empty() {
        return "in many places".to_owned();
    }
    let mostly = if left.saturating_mul(5) > cells.len() {
        "mostly "
    } else {
        ""
    };
    match named.as_slice() {
        [first @ .., before, last] => {
            let first = first.iter().flat_map(|name| [*name, ", "]);
            let first: String = first.collect();
            format!("{mostly}{first}{before} and {last}")
        }
        rest => rest.concat(),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "mask_areas_tests.rs"]
mod tests;
