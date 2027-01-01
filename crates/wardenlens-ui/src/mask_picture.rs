//! Where a cell of the motion mask lies on the picture (task #832): the pure geometry of the overlay, in whole CSS pixels.
//!
//! ```text
//! +----------- box ------------+
//! |  bar  |  0,0          |bar |     The browser fits the picture into the box without changing its shape (`object-fit:
//! |       |    picture    |    |     contain`), so bars can be left over. The grid covers the picture and nothing else,
//! |       |        31,23  |    |     whatever its shape is: the analysis scales every picture to the same 320x240 first.
//! +----------------------------+
//! ```

use std::fmt::Write as _;

use crate::layout::Viewport;
use crate::mask_areas::{COLUMNS, CellSet, ROWS};
use crate::stream::Status;

/// The part of the box that the picture covers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Place {
    /// Between the left edges of the box and of the picture.
    pub left: u32,
    /// Between the top edges.
    pub top: u32,
    /// The width of the picture.
    pub width: u32,
    /// Its height.
    pub height: u32,
}

/// `length * part / whole`, rounded to the nearest pixel.
fn scaled(length: u32, part: u32, whole: u32) -> u32 {
    let half = u64::from(whole) / 2;
    u64::from(length)
        .saturating_mul(part.into())
        .saturating_add(half)
        .checked_div(whole.into())
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(length)
}

/// Where a picture of `width` by `height` pixels lies in `outer`. While its size is not known the grid gets the whole box.
#[must_use]
pub fn place_in(outer: Viewport, [width, height]: [u32; 2]) -> Place {
    let whole = Place {
        left: 0,
        top: 0,
        width: outer.width,
        height: outer.height,
    };
    if width == 0 || height == 0 {
        return whole;
    }
    let area = |a: u32, b: u32| u64::from(a).saturating_mul(b.into());
    if area(outer.width, height) > area(outer.height, width) {
        let shown = scaled(outer.height, width, height);
        Place {
            left: outer.width.saturating_sub(shown) / 2,
            width: shown,
            ..whole
        }
    } else {
        let shown = scaled(outer.width, height, width);
        Place {
            top: outer.height.saturating_sub(shown) / 2,
            height: shown,
            ..whole
        }
    }
}

/// The cells `from` (included) to `to` (not) of `count` as pixels of `length`. A cell ends where the next one begins; it is at
/// least one pixel, so that none vanishes from a small picture.
fn span(from: u32, to: u32, count: u32, length: u32) -> [u32; 2] {
    let begin = scaled(length, from, count).min(length.saturating_sub(1));
    let end = scaled(length, to, count).max(begin.saturating_add(1));
    [begin, end]
}

/// The cell at the pixel `x`, `y` of the box. Outside the picture, in a bar or beyond the box, it is the nearest one if
/// `is_dragging`, else none.
#[must_use]
pub fn cell_at(place: Place, [x, y]: [i32; 2], is_dragging: bool) -> Option<[u32; 2]> {
    let along = |at: i32, begin: u32, length: u32, count: u32| {
        let inside = i64::from(at).saturating_sub(begin.into());
        let last = i64::from(length).checked_sub(1).filter(|last| *last >= 0)?;
        if !is_dragging && !(0..=last).contains(&inside) {
            return None;
        }
        let pixel = u32::try_from(inside.clamp(0, last)).ok()?;
        (0..count).find(|cell| span(*cell, cell.saturating_add(1), count, length)[1] > pixel)
    };
    Some([
        along(x, place.left, place.width, COLUMNS)?,
        along(y, place.top, place.height, ROWS)?,
    ])
}

/// The `d` of an SVG path that covers `cells` on a picture of this size; empty if there are none.
#[must_use]
pub fn path(cells: &CellSet, place: Place) -> String {
    let mut path = String::new();
    if place.width == 0 || place.height == 0 {
        return path;
    }
    for run in cells.runs() {
        let [left, right] = span(run.from, run.to, COLUMNS, place.width);
        let [top, bottom] = span(run.row, run.row.saturating_add(1), ROWS, place.height);
        let _ = write!(path, "M{left} {top}H{right}V{bottom}H{left}Z"); // a String takes everything
    }
    path
}

/// The `patternTransform` of the patterns on a picture of this size. Their tiles are about 6 pixels, like a cell on the
/// narrowest phone (8.7 x 6.5 pixels at 360), so that each cell shows what it is; where a cell is 9 pixels high they are 9.
#[must_use]
pub const fn pattern_scale(place: Place) -> &'static str {
    if place.height < 9 * ROWS {
        "scale(1)"
    } else {
        "scale(1.5)"
    }
}

/// What the page knows of the smaller stream of the camera. The filter watches that one, so the areas belong to its picture:
/// that of the main stream can show another part of the scene.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SubStream {
    /// The server was not asked yet, or has not answered.
    #[default]
    NotRead,
    /// It gave no answer; the page asks again.
    NotKnown,
    /// Whether there is one.
    Known(bool),
}

impl SubStream {
    /// The answer to a read of the camera: whether it has one, or `None` if there was no answer.
    #[must_use]
    pub fn of(has_sub: Option<bool>) -> Self {
        has_sub.map_or(Self::NotKnown, Self::Known)
    }

    /// Whether there is one, if that is known. Without that no stream may be shown.
    #[must_use]
    pub const fn known(self) -> Option<bool> {
        match self {
            Self::Known(has_sub) => Some(has_sub),
            Self::NotRead | Self::NotKnown => None,
        }
    }
}

/// What there is of the picture under the grid.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Picture {
    /// It is on its way.
    #[default]
    Waiting,
    /// It is there.
    Shown,
    /// It does not come; the player tries again.
    Lost,
    /// It will not come.
    Refused,
    /// Which stream to show is not known; the page asks again.
    NotKnown,
}

impl Picture {
    /// The player is in `status` now, for a camera of which `sub` is known. A new attempt does not take the message about the
    /// last one away.
    #[must_use]
    pub const fn after(self, sub: SubStream, status: Status) -> Self {
        if matches!(sub, SubStream::NotKnown) {
            return Self::NotKnown;
        }
        match status {
            Status::Connecting if matches!(self, Self::Lost) => Self::Lost,
            Status::Stopped | Status::Connecting => Self::Waiting,
            Status::Playing => Self::Shown,
            Status::Retrying => Self::Lost,
            Status::Failed => Self::Refused,
        }
    }

    /// The value of the `data-picture` attribute.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Waiting => "waiting",
            Self::Shown => "shown",
            Self::Lost => "lost",
            Self::Refused => "refused",
            Self::NotKnown => "not-known",
        }
    }

    /// Why there is no picture; empty if there is one.
    #[must_use]
    pub const fn text(self) -> &'static str {
        match self {
            Self::Shown => "",
            Self::Waiting => "Waiting for the live picture\u{2026}",
            Self::Lost => {
                "There is no live picture of this camera just now. This page keeps trying. The areas are at the right place without it."
            }
            Self::Refused => {
                "The live picture of this camera cannot be shown here. The areas are at the right place without it."
            }
            Self::NotKnown => {
                "The server has not said which picture of this camera the filter watches, so none is shown. This page keeps asking. The areas are at the right place without it."
            }
        }
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
#[path = "mask_picture_tests.rs"]
mod tests;
